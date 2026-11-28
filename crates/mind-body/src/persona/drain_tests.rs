//! The drain (map 16.36.2, cut L2): one start through fake organs, each recording into one shared log so the order of
//! put, trace append and ack can be read.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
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
    /// The transactions the homeserver remembers, by id, and the event each made; `forgot` is its memory expiring.
    txn: RefCell<BTreeMap<String, String>>,
    forgot: Cell<bool>,
    /// The rooms whose sends fail on the way, as a homeserver that is down does.
    down: RefCell<Vec<String>>,
    /// The next send lands and its answer is lost on the way back.
    answer_lost: Cell<bool>,
    /// The mouth answers every resend `ResendUnknown`: it does not remember the id.
    resend_unknown: Cell<bool>,
    /// The mouth vouches only for a resend of an id it was sent before, as the real one does (it remembers what it reached the PUT with).
    vouches_attempted: Cell<bool>,
    /// Rooms where the homeserver is down before every PUT: the mouth answers `NotSent` for a send into them.
    not_sent_rooms: RefCell<Vec<String>>,
    /// The mouth answers every send with this refusal.
    refuse: Cell<Option<crate::chat_client::Refusal>>,
    /// Every id a send came under, retries and deduped ones included.
    attempts: RefCell<Vec<String>>,
    log: Log,
}

impl Chat for Rc<FakeMouth> {
    fn pending(&self, after: u64) -> Result<ChatPending> {
        self.reads.set(self.reads.get() + 1);
        Ok(ChatPending { persona: "eureka".into(), deliveries: self.held.borrow().iter().filter(|delivery| delivery.seq > after).take(self.page.get()).cloned().collect(), tail: Some(self.tail.borrow().clone()), tail_gaps: vec![] })
    }
    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        if self.not_sent_rooms.borrow().contains(&request.room_alias) {
            return Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: None, refusal: Some(crate::chat_client::Refusal::NotSent), newer: vec![] });
        }
        let attempted = self.attempts.borrow().contains(&request.request_id);
        self.attempts.borrow_mut().push(request.request_id.clone());
        if let Some(refusal) = self.refuse.get() {
            return Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: None, refusal: Some(refusal), newer: vec![] });
        }
        if request.resend && (self.resend_unknown.get() || self.vouches_attempted.get() && !attempted) {
            return Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: None, refusal: Some(crate::chat_client::Refusal::ResendUnknown), newer: vec![] });
        }
        if self.down.borrow().contains(&request.room_alias) {
            bail!("the homeserver did not answer");
        }
        let remembered = self.txn.borrow().get(&request.request_id).cloned();
        if let Some(event) = remembered.filter(|_| !self.forgot.get()) {
            return Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: Some(event), refusal: None, newer: vec![] });
        }
        self.sent.borrow_mut().push(request.clone());
        self.log.borrow_mut().push("send".into());
        let event = format!("$sent-{}", self.sent.borrow().len());
        self.tail.borrow_mut().push(crate::chat_client::TailLine { room: request.room_alias.clone(), event_id: event, at_unix_ms: BASE_MS + 500 * self.sent.borrow().len() as u64, sender: "@eureka:gamecult.org".into(), form: Form::Message, basis: None, body: request.text.clone(), reply_to: Default::default() });
        self.txn.borrow_mut().insert(request.request_id.clone(), format!("$sent-{}", self.sent.borrow().len()));
        if self.answer_lost.replace(false) {
            bail!("the answer did not come");
        }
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
    /// The one record key that cannot be written, as a file that is gone read-only would be.
    fail_key: RefCell<Option<String>>,
    /// The trace cannot be written (the state directory is full).
    fail: Cell<bool>,
    /// How many more writes land before the trace stops taking them.
    allow: Cell<usize>,
    log: Log,
}

impl Trace for Rc<MemTrace> {
    fn record(&self, key: &str, record: &Value) -> Result<()> {
        if self.fail.get() || self.allow.get() == 0 || self.fail_key.borrow().as_deref() == Some(key) {
            bail!("no space left on device");
        }
        self.allow.set(self.allow.get() - 1);
        self.log.borrow_mut().push("trace".into());
        let mut rows = self.rows.borrow_mut();
        match rows.iter_mut().find(|(held, _)| held == key) {
            Some(row) => row.1 = record.clone(),
            None => rows.push((key.to_owned(), record.clone())),
        }
        Ok(())
    }
}

impl TraceView for Rc<MemTrace> {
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
        let mouth = Rc::new(FakeMouth { held: RefCell::new(deliveries), down: RefCell::default(), sent: RefCell::default(), acks: RefCell::default(), reads: Cell::new(0), ack_fails: Cell::new(false), page: Cell::new(usize::MAX), tail: RefCell::default(), txn: RefCell::default(), forgot: Cell::new(false), answer_lost: Cell::new(false), resend_unknown: Cell::new(false), vouches_attempted: Cell::new(false), refuse: Cell::new(None), attempts: RefCell::default(), not_sent_rooms: RefCell::default(), log: log.clone() });
        let store = Rc::new(FakeStore { stored: RefCell::new(control()), puts: RefCell::default(), outside: Cell::new(0), log: log.clone() });
        let trace = Rc::new(MemTrace { rows: RefCell::default(), fail_key: RefCell::default(), fail: Cell::new(false), allow: Cell::new(usize::MAX), log: log.clone() });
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
    assert_eq!(events, ["trace", "trace", "send", "trace", "ack", "trace", "trace", "send", "trace", "ack"], "each turn's record is written before its send, the send's mark just before the mouth, receipts follow, and the ack follows them: {log:?}");
    let ids: Vec<String> = rig.mouth.sent.borrow().iter().map(|request| request.request_id.clone()).collect();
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
    assert!(rows[0].1["put_refused"].is_string(), "the refusal is kept: {:?}", rows[0].1);
    assert_eq!(rig.log().iter().position(|event| event == "trace"), Some(0), "the record comes before the puts: {:?}", rig.log());
    assert!(rig.store.puts.borrow().is_empty(), "nothing of hers landed");
    drop(rows);
    // Told at her next real turn, once, though a failed wake and a later turn in another room come after the record.
    let telling = Rc::new(RefCell::new(Vec::new()));
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "again"));
    rig.run(Spy { inner: scripted(false), prompts: telling.clone() });
    assert!(telling.borrow().iter().any(|prompt| prompt.contains("was not kept")), "told at her next real turn: {:?}", telling.borrow());
    let again = Rc::new(RefCell::new(Vec::new()));
    rig.mouth.held.borrow_mut().push(line(3, &room(1), META, "and again"));
    rig.run(Spy { inner: scripted(false), prompts: again.clone() });
    assert!(!again.borrow().iter().any(|prompt| prompt.contains("was not kept")), "told once: {:?}", again.borrow());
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

/// Her trace stops being writable once the oldest room's failed turn has landed: the room-1 answer is never sent, for it has no
/// record, while the failed turn holds the ack below it.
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

/// A reply whose record did not land was never sent; the next start answers the line once, under the id of the line.
#[test]
fn t_l2_a_reply_whose_record_did_not_land_was_not_sent_and_goes_out_once_later() {
    let rig = Rig::new(vec![line(1, &room(2), META, "FAILME bravo"), line(2, &room(1), META, "alpha")]);
    rig.run(TraceDiesAfterTheFailedTurn { inner: failing(OUTAGE), trace: rig.trace.clone() });
    assert_eq!(sends_to(&rig, &room(1)), 0, "no record, no send");
    rig.trace.fail.set(false);
    rig.run(failing(OUTAGE));
    let ids: Vec<String> = rig.mouth.sent.borrow().iter().filter(|request| request.room_alias == room(1)).map(|request| request.request_id.clone()).collect();
    assert_eq!(ids, ["l$e2:s0"], "one send, under the line's id");
    assert_eq!(rig.held_seqs(), [1, 2], "the outage holds the ack, as it should");
}

/// A beat whose record cannot land speaks nothing.
#[test]
fn t_l2_a_beat_whose_record_cannot_land_speaks_nothing() {
    let rig = Rig::new(vec![]);
    rig.trace.fail.set(true);
    rig.run(scripted(false));
    rig.run(scripted(false));
    assert!(rig.mouth.sent.borrow().is_empty());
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
    assert_eq!(rig.mouth.sent.borrow().iter().map(|request| request.request_id.clone()).collect::<Vec<_>>(), ["l$e1:s0"], "the heartbeat woke her for the hello: she answers it");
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
    rig.mouth.sent.borrow().iter().map(|request| request.request_id.clone()).collect()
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
/// A model that must not be asked: the turn is already decided.
struct Never;

impl Model for Never {
    fn ask(&self, _: &str, _: &str, _: &str, _: Option<&str>) -> std::result::Result<Answer, Failed> {
        panic!("the model was asked again for a turn her trace already decides");
    }
}

static VARIED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Soul s9 not-sent-past-window-untold. A send never handed over (the homeserver down before every PUT in its room) reaches the window while she has
/// later turns elsewhere: it is refused as not sent, on its old record, and her words are in the prompt of her next real turn, which is not the last record's.
#[test]
fn t_l3_a_send_not_sent_past_the_window_is_told_at_her_next_real_turn_after_later_turns() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.not_sent_rooms.borrow_mut().push(room(1));
    rig.run(varying());
    let owed_text = rig.trace.rows.borrow()[0].1["owed"][0]["text"].as_str().unwrap_or_default().to_owned();
    assert!(!owed_text.is_empty());
    rig.mouth.held.borrow_mut().push(line(2, &room(2), META, "over here"));
    rig.run(scripted(false));
    rig.ticks.set(rig.ticks.get() + 1800);
    rig.run(Never);
    assert_eq!(rig.trace.rows.borrow()[0].1["refused_sends"][0]["refusal"], "not_sent_past_the_window");
    rig.mouth.not_sent_rooms.borrow_mut().clear();
    rig.mouth.held.borrow_mut().push(line(3, &room(1), META, "did you get my hello?"));
    let prompts = Rc::new(RefCell::new(Vec::new()));
    rig.run(Spy { inner: scripted(false), prompts: prompts.clone() });
    assert!(prompts.borrow().iter().any(|prompt| prompt.contains(&owed_text)), "her words are told at her next real turn: {:?}", prompts.borrow());
    // Told once: the turn after has no word of it.
    rig.mouth.held.borrow_mut().push(line(4, &room(1), META, "and now?"));
    let later = Rc::new(RefCell::new(Vec::new()));
    rig.run(Spy { inner: scripted(false), prompts: later.clone() });
    assert!(!later.borrow().iter().any(|prompt| prompt.contains(&owed_text)), "told once: {:?}", later.borrow());
}

/// Soul s9 told-unknown-restamped. An unknown that has been told sits in a record that still owes a sibling; paying the sibling rewrites the record and keeps
/// the unknown's first stamp, so it is not told again and its room is not held again.
#[test]
fn t_l3_a_told_unknown_keeps_its_first_stamp_when_its_record_is_rewritten() {
    let rig = Rig::new(vec![]);
    rig.mouth.vouches_attempted.set(true);
    let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() - Duration::seconds(60);
    rig.trace.rows.borrow_mut().push(("n0-t0".into(), json!({ "key": "n0-t0", "room": room(1), "held": [], "owed": [
        { "id": "la:s0", "room": room(1), "text": "ZULU old line", "handed": true }, { "id": "la:s1", "room": room(1), "text": "YANKEE sibling" }], "posted": [], "refused_sends": [], "edited": [], "at": at.to_rfc3339() })));
    rig.run(Never);
    let first = rig.trace.rows.borrow()[0].1["unknown_sends"][0]["seq"].clone();
    assert!(first.is_u64(), "stamped when it went unknown");
    rig.mouth.held.borrow_mut().push(line(1, &room(1), META, "hello"));
    let telling = Rc::new(RefCell::new(Vec::new()));
    rig.run(Spy { inner: scripted(false), prompts: telling.clone() });
    assert!(telling.borrow().iter().any(|prompt| prompt.contains("ZULU")), "told at her next real turn");
    rig.run(Never);
    let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
    assert_eq!(rows[0]["unknown_sends"][0]["seq"], first, "the rewrite that paid the sibling kept the first stamp: {}", rows[0]);
    assert!(crate::projection::untold_rooms(&rows).is_empty(), "its room is not held again");
    assert!(texts(&rig, &room(1)).iter().any(|text| text == "YANKEE sibling"), "the sibling was paid");
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "are you there?"));
    let again = Rc::new(RefCell::new(Vec::new()));
    rig.run(Spy { inner: scripted(false), prompts: again.clone() });
    assert!(!again.borrow().iter().any(|prompt| prompt.contains("ZULU")), "told once, not again after the rewrite: {:?}", again.borrow());
}

/// Soul s9 ahead-trace-failure-unpinned (mutant S1). A write ahead her trace refuses stops the mouth call: nothing is handed over that her record does not say.
#[test]
fn t_l3_a_write_ahead_her_trace_refuses_stops_the_mouth_call() {
    let rig = Rig::new(vec![]);
    unhanded_record(&rig, "n0-t0", 60, &[("l1:s0", &room(1), "hello")]);
    rig.trace.allow.set(0);
    assert!(matches!(rig.run(Never), Outcome::Failed(_)), "the start cannot rewrite its record");
    assert!(rig.mouth.attempts.borrow().is_empty() && rig.mouth.sent.borrow().is_empty(), "no PUT was attempted: {:?}", rig.mouth.attempts.borrow());
}

/// A model whose words differ on every render, as a live one's do.
fn varying() -> Scripted {
    Scripted::new(|_| format!("He nods. <typed>Answer number {}.</typed>", VARIED.fetch_add(1, std::sync::atomic::Ordering::SeqCst))).interpreting(drafted_lines)
}

fn texts(rig: &Rig, room: &str) -> Vec<String> {
    rig.mouth.sent.borrow().iter().filter(|request| request.room_alias == room).map(|request| request.text.clone()).collect()
}

/// A send whose answer never came is owed by her record, and the next start sends it as it was recorded, under the id it was
/// recorded with: it does not ask the model again, so words that would differ cannot make a second answer to the line.
/// (Soul s4 rerender-posts-second-answer.)
#[test]
fn t_l2_a_send_that_did_not_answer_goes_out_again_as_recorded_and_the_model_is_not_asked() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.answer_lost.set(true);
    rig.run(varying());
    let first = texts(&rig, &room(1));
    assert_eq!(first.len(), 1, "it landed, and its answer was lost");
    let owing = rig.trace.rows.borrow()[0].1.clone();
    assert!(owing["owed"].as_array().is_some_and(|owed| owed.len() == 1) && owing["posted"] == json!([]), "her record owes it: {owing}");
    assert_eq!(rig.held_seqs(), [1], "an owed line is not decided: the ack waits");
    assert_eq!(rig.run(Never), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 0 });
    assert_eq!(texts(&rig, &room(1)), first, "the room shows it once: the homeserver answered the same id with the event it made");
    let ids: std::collections::BTreeSet<String> = rig.mouth.attempts.borrow().iter().cloned().collect();
    assert_eq!(ids.len(), 1, "both under one id: {:?}", rig.mouth.attempts.borrow());
    let record = rig.trace.rows.borrow()[0].1.clone();
    assert!(record.get("owed").is_none() && record["posted"][0]["event"] == "$sent-1" && record["posted"][0]["text"] == first[0].as_str(), "settled: {record}");
    assert_eq!(rig.trace.rows.borrow().len(), 1, "one record, rewritten");
}

/// Her record is written before anything is sent, and its receipts after; when the rewrite is the write that fails, the lines are
/// still owed under their ids, and the next start repeats them rather than rendering the line again. (Soul s4
/// rerender-posts-second-answer, the trace that dies after the send.)
#[test]
fn t_l2_a_trace_that_dies_after_the_send_repeats_the_recorded_words_not_new_ones() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.trace.allow.set(2); // the decision and the mark land; the receipts do not
    rig.run(varying());
    rig.trace.allow.set(usize::MAX);
    let first = texts(&rig, &room(1));
    rig.run(Never);
    assert_eq!(texts(&rig, &room(1)), first, "one answer to the line");
    assert!(rig.held_seqs().is_empty());
}

/// A record that cannot be written sends nothing: no line goes out that her trace does not hold, so a lost record can never be
/// followed by a second, different answer.
#[test]
fn t_l2_a_trace_that_cannot_be_written_sends_nothing_and_acks_nothing() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.trace.fail.set(true);
    rig.run(varying());
    rig.run(varying());
    assert!(rig.mouth.sent.borrow().is_empty() && rig.held_seqs() == [1], "nothing sent, the line still pending");
    rig.trace.fail.set(false);
    rig.run(varying());
    assert_eq!(sends_to(&rig, &room(1)), 1, "once her record lands, one answer");
    assert!(rig.held_seqs().is_empty());
}

/// The homeserver forgets a transaction id after 30 to 60 minutes, so a send still owed after that is recorded unknown, never posted
/// again, and the line is decided. (Soul s3 send-id-dedupe-window.)
#[test]
fn t_l2_a_send_owed_past_the_homeservers_memory_is_unknown_and_posts_nothing_twice() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.answer_lost.set(true);
    rig.run(scripted(false));
    assert_eq!(rig.mouth.sent.borrow().len(), 1);
    rig.mouth.tail.borrow_mut().clear();
    rig.mouth.forgot.set(true);
    rig.ticks.set(rig.ticks.get() + 3600);
    rig.run(Never);
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "no second post, though the homeserver forgot the id");
    let record = rig.trace.rows.borrow()[0].1.clone();
    assert_eq!(record["unknown_sends"][0]["text"], rig.mouth.sent.borrow()[0].text, "{record}");
    assert!(record["refused_sends"].as_array().is_some_and(Vec::is_empty) && record["posted"].as_array().is_some_and(Vec::is_empty), "neither posted nor refused: {record}");
    assert!(rig.held_seqs().is_empty(), "the line is decided");
}

/// A trace that holds a decision with its lines sent is all that decides a line: a start that finds the same line pending again
/// (its ack failed) neither asks the model nor sends.
#[test]
fn t_l2_a_decided_line_pending_behind_a_failed_ack_is_not_asked_again() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.ack_fails.set(true);
    rig.run(scripted(false));
    rig.mouth.ack_fails.set(false);
    assert_eq!(rig.run(Never), Outcome::Drained { turns: 0, acked_through: Some(1), put_refused: 0 });
    assert_eq!(sends_to(&rig, &room(1)), 1);
}

fn owed_of(rig: &Rig) -> Vec<Value> {
    rig.trace.rows.borrow().iter().filter(|(_, record)| record["owed"].as_array().is_some_and(|owed| !owed.is_empty())).map(|(_, record)| record["owed"].clone()).collect()
}

/// A hello she decided whose send answer was lost: a later start that no line woke sends it as recorded, once, and acks it.
#[test]
fn t_l3_an_owed_send_goes_out_at_the_next_start_whatever_woke_it() {
    let rig = Rig::new(vec![line(1, MINDS, "@deru:gamecult.org", "hello all")]);
    rig.mouth.answer_lost.set(true);
    rig.run_woken(scripted(false), &["$e1"]);
    assert_eq!((owed_of(&rig).len(), rig.held_seqs()), (1, vec![1]), "the send is owed and the ack stays below it");
    rig.run_woken(Never, &["$e1"]);
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "one post under the one id");
    assert!(owed_of(&rig).is_empty(), "the record settled");
    assert!(rig.held_seqs().is_empty(), "and the line is acked once its send is");
}

/// The owed send of one room goes out in a start woken for another room only (S8), before that room's turn.
#[test]
fn t_l3_an_owed_send_goes_out_in_a_start_woken_for_another_room() {
    let rig = Rig::new(vec![line(1, MINDS, "@deru:gamecult.org", "hello all")]);
    rig.mouth.answer_lost.set(true);
    rig.run_woken(scripted(false), &["$e1"]);
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "ping"));
    rig.run(scripted(false));
    assert!(owed_of(&rig).is_empty(), "the hello's send is settled by a start that was woken for the dm");
    assert_eq!(rig.mouth.sent.borrow().len(), 2, "the hello's one post and the dm's answer");
    assert!(rig.held_seqs().is_empty());
}

/// The ack never passes a line whose send is still owed, however the start was woken.
#[test]
fn t_l3_the_ack_stays_below_a_line_whose_send_is_still_owed() {
    let rig = Rig::new(vec![line(1, MINDS, "@deru:gamecult.org", "hello all"), line(2, &room(1), META, "ping")]);
    rig.mouth.answer_lost.set(true);
    rig.run_woken(scripted(false), &["$e1", "$e2"]);
    assert_eq!(owed_of(&rig).len(), 1, "the hello's send is owed");
    assert_eq!(rig.held_seqs(), [1, 2], "the ack stops below the owed line though her trace holds it decided, and the line after it waits with it");
}

/// A send owed past the homeserver's memory is recorded unknown, stamped and logged, and never decided or sent again.
#[test]
fn t_l3_a_send_with_no_answer_in_the_window_is_recorded_unknown_stamped_and_not_decided_again() {
    let rig = Rig::new(vec![line(1, MINDS, "@deru:gamecult.org", "hello all")]);
    rig.mouth.answer_lost.set(true);
    rig.run_woken(scripted(false), &["$e1"]);
    rig.mouth.forgot.set(true);
    rig.ticks.set(rig.ticks.get() + 3600);
    rig.run_woken(Never, &["$e1"]);
    {
        let rows = rig.trace.rows.borrow();
        let record = &rows[0].1;
        assert_eq!(record["unknown_sends"][0]["room"], MINDS);
        assert!(record["unknown_sends"][0]["seq"].is_u64(), "{record}");
        assert!(record.get("owed").is_none() && record["posted"] == json!([]) && record["refused_sends"] == json!([]), "{record}");
    }
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "nothing was posted twice");
    assert_eq!(rig.trace.rows.borrow().len(), 1, "the line stays decided by its one record");
}

/// Soul's q1: words in the room's tail are never proof that a send posted. Her later line whose words are a prefix of the owed
/// send's, the same words, a bare ellipsis or a clipped real line each leave the send unknown, never posted, never sent again.
#[test]
fn t_l3_words_in_the_room_are_never_a_receipt() {
    for (name, said, owed) in [("prefix", "Thanks!", "Thanks! I will read the PR tonight."), ("identical", "On it.", "On it."), ("ellipsis-only", "\u{2026}", "Anything at all."), ("clipped-real", "Thanks! I will read\u{2026}", "Thanks! I will read the PR tonight.")] {
        let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
        let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap();
        rig.trace.rows.borrow_mut().push(("n0-t0".into(), json!({ "key": "n0-t0", "room": room(1), "held": ["$e1"], "owed": [{ "id": "l$e1:s0", "room": room(1), "text": owed, "handed": true }], "posted": [], "refused_sends": [], "at": at.to_rfc3339() })));
        rig.mouth.tail.borrow_mut().push(crate::chat_client::TailLine { room: room(1), event_id: "$later".into(), at_unix_ms: BASE_MS + 600_000, sender: "@eureka:gamecult.org".into(), form: Form::Message, basis: None, body: said.into(), reply_to: Default::default() });
        rig.mouth.forgot.set(true);
        rig.ticks.set(3600);
        rig.run(Never);
        let record = rig.trace.rows.borrow()[0].1.clone();
        assert_eq!(record["posted"], json!([]), "{name}: the tail proves nothing: {record}");
        assert_eq!(record["unknown_sends"][0]["text"], owed, "{name}: {record}");
        assert!(record["refused_sends"] == json!([]) && record["unknown_sends"][0]["seq"].is_u64(), "{name}: {record}");
        assert!(rig.mouth.sent.borrow().is_empty(), "{name}: past the window nothing is sent");
    }
}

/// Within the window a retry goes out under the recorded id, and the homeserver's answer to it, the event the first try made, is the
/// receipt: posted with that event id, and nothing posted twice.
#[test]
fn t_l3_a_retry_under_the_recorded_id_is_receipted_by_the_event_the_mouth_answers_with() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.answer_lost.set(true);
    rig.run(scripted(false));
    rig.run(Never);
    let record = rig.trace.rows.borrow()[0].1.clone();
    assert_eq!(record["posted"][0]["event"], "$sent-1", "{record}");
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "one post");
    assert_eq!(rig.mouth.attempts.borrow().len(), 2, "tried twice");
    assert!(record.get("owed").is_none() && record.get("unknown_sends").is_none(), "{record}");
}

/// Soul's q2: a send that is unknown is told at her next real turn exactly once, even when a start set a struck line aside before
/// that turn, and after failed wakes.
#[test]
fn t_l3_an_unknown_send_is_told_at_her_next_real_turn_exactly_once_though_a_line_was_set_aside_between() {
    for aside in [false, true] {
        let rig = Rig::new(vec![line(1, MINDS, "@deru:gamecult.org", "hello all")]);
        rig.mouth.answer_lost.set(true);
        rig.run_woken(scripted(false), &["$e1"]);
        rig.mouth.forgot.set(true);
        rig.ticks.set(rig.ticks.get() + 3600);
        rig.run_woken(Never, &["$e1"]);
        let records = |rig: &Rig| rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect::<Vec<Value>>();
        if aside {
            rig.mouth.held.borrow_mut().push(line(2, &room(2), META, "FAILME x"));
            rig.run(failing(REFUSED));
            rig.run(failing(REFUSED));
        }
        rig.mouth.held.borrow_mut().push(line(3, &room(3), META, "hi"));
        rig.run(failing(REFUSED));
        assert_eq!(set_aside(&rig), aside, "the struck line was set aside before the turn");
        let all = records(&rig);
        let before_turn: Vec<Value> = all.iter().filter(|record| record["room"] != json!(room(3))).cloned().collect();
        let told = |records: &[Value]| crate::projection::history(records).last_outcome.map(|last| last["untold"].clone());
        let row = json!({ "kind": "unknown", "room": MINDS, "text": rig.mouth.sent.borrow()[0].text });
        assert!(told(&before_turn).is_some_and(|rows| rows.as_array().is_some_and(|rows| rows.contains(&row) && rows.len() == 1 + 2 * usize::from(aside))), "aside={aside}: told at her next turn, with the line set aside and the turns that failed on it");
        rig.run(scripted(false));
        assert_eq!(told(&records(&rig)), Some(Value::Null), "aside={aside}: told once");
    }
}

/// A send that got no answer holds back every later send into its room for the rest of the start, so her lines never arrive out of
/// order; another room's sends are not held.
#[test]
fn t_l3_a_send_with_no_answer_holds_back_what_is_newer_in_its_room_only() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.down.borrow_mut().push(room(1));
    rig.run(varying());
    assert_eq!(owed_of(&rig).len(), 1, "the first send is owed");
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "again"));
    rig.mouth.held.borrow_mut().push(line(3, &room(2), META, "elsewhere"));
    rig.run(varying());
    assert_eq!(texts(&rig, &room(2)).len(), 1, "another room's send is not held");
    assert!(texts(&rig, &room(1)).is_empty(), "nothing newer than the lost send reached its room");
    let ids = rig.mouth.attempts.borrow().clone();
    assert_eq!(ids.iter().filter(|id| id.starts_with("l$e1")).count(), 2, "the owed send was retried once: {ids:?}");
    assert!(!ids.iter().any(|id| id.starts_with("l$e2")), "the newer send was not even tried in her room: {ids:?}");
    rig.mouth.down.borrow_mut().clear();
    rig.run(Never);
    let order: Vec<String> = rig.mouth.sent.borrow().iter().filter(|request| request.room_alias == room(1)).map(|request| request.request_id.clone()).collect();
    assert_eq!(order.len(), 2, "both arrive once the homeserver answers: {order:?}");
    assert!(order[0].starts_with("l$e1") && order[1].starts_with("l$e2"), "in the order she decided them: {order:?}");
}

/// A start that only pays a send owed takes no beat turn on top of it.
#[test]
fn t_l3_a_start_that_paid_a_send_owed_takes_no_beat_turn() {
    let rig = Rig::new(vec![]);
    let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap();
    rig.trace.rows.borrow_mut().push(("n0-t0".into(), json!({ "key": "n0-t0", "room": room(1), "held": [], "owed": [{ "id": "b1-t0:s0", "room": room(1), "text": "good morning" }], "posted": [], "refused_sends": [], "at": at.to_rfc3339() })));
    rig.run(Never);
    assert_eq!(texts(&rig, &room(1)), ["good morning"]);
    assert_eq!(rig.trace.rows.borrow().len(), 1, "no new record: the model was not asked");
}

/// Soul's p9: a record that cannot be written puts nothing; the retry applies her memory of the turn once.
#[test]
fn t_l3_a_retry_after_a_failed_record_applies_her_proposals_once() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.trace.fail.set(true);
    rig.run(scripted(true));
    rig.run(scripted(true));
    assert!(rig.store.puts.borrow().is_empty(), "no put without its record");
    rig.trace.fail.set(false);
    rig.run(scripted(true));
    let stored = rig.store.stored.borrow().clone();
    let ids: Vec<&str> = stored["thoughtMemory"]["shortTerm"].as_array().into_iter().flatten().filter_map(|entry| entry["id"].as_str()).filter(|id| id.starts_with('l')).collect();
    assert_eq!((rig.store.puts.borrow().len(), ids.len()), (1, 1), "{ids:?}");
}

/// A set-aside line is acked past only once its record landed (S10).
#[test]
fn t_l3_the_ack_waits_for_a_set_aside_lines_record() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME hello")]);
    rig.run(failing(REFUSED));
    rig.run(failing(REFUSED));
    rig.trace.fail.set(true);
    rig.run(failing(REFUSED));
    assert!(!set_aside(&rig) && rig.held_seqs() == [1], "its record did not land, so the line is not acked past");
    rig.trace.fail.set(false);
    rig.run(failing(REFUSED));
    assert!(set_aside(&rig) && rig.held_seqs().is_empty());
}

/// The heartbeat's reader opens nothing for write: the lock file stays absent where `records()` of the owner would make it.
#[test]
fn t_l3_the_snapshot_reader_creates_no_lock_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("persona-trace.cc");
    let owner = FileTrace::new(&path);
    owner.record("n0-t0", &json!({ "held": ["$e1"], "at": "2026-11-28T00:00:00Z" })).unwrap();
    owner.record("n1-t0", &json!({ "held": ["$e2"], "at": "2026-11-28T00:01:00Z" })).unwrap();
    let lock = dir.path().join("persona-trace.cc.lock");
    std::fs::remove_file(&lock).unwrap();
    let seen = TraceSnapshot::new(&path).records().unwrap();
    assert_eq!(seen, owner.records().unwrap().into_iter().rev().rev().collect::<Vec<_>>());
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(seen.len(), 2);
    assert!(TraceSnapshot::new(&path).records().is_ok() && !lock.exists(), "a snapshot creates no lock file");
    assert!(TraceSnapshot::new(dir.path().join("absent.cc")).records().unwrap().is_empty());
}

/// A record of hers owing `sends` (id, room, text), each handed to the mouth, `age_s` seconds before the rig's clock begins: what an attempt whose answer
/// did not come leaves.
fn owing_record(rig: &Rig, key: &str, age_s: i64, sends: &[(&str, &str, &str)]) {
    owing_record_as(rig, key, age_s, sends, true);
}

/// The same record as written ahead, with no send yet handed to the mouth: what a start killed before its first send leaves.
fn unhanded_record(rig: &Rig, key: &str, age_s: i64, sends: &[(&str, &str, &str)]) {
    owing_record_as(rig, key, age_s, sends, false);
}

fn owing_record_as(rig: &Rig, key: &str, age_s: i64, sends: &[(&str, &str, &str)], handed: bool) {
    let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() - Duration::seconds(age_s);
    let owed: Vec<Value> = sends.iter().map(|(id, room, text)| if handed { json!({ "id": id, "room": room, "text": text, "handed": true }) } else { json!({ "id": id, "room": room, "text": text }) }).collect();
    rig.trace.rows.borrow_mut().push((key.into(), json!({ "key": key, "room": sends[0].1, "held": [], "owed": owed, "posted": [], "refused_sends": [], "edited": [], "at": at.to_rfc3339() })));
}

/// Soul s7 newer-after-unknown. When an older send in a room turns unknown in a start, no newer line goes into that room until she has
/// been told, which is at her next real turn; another room is not held. Then they go out, in the order she decided them.
#[test]
fn t_l3_no_newer_line_goes_into_a_room_after_an_older_send_there_turned_unknown_until_she_is_told() {
    let rig = Rig::new(vec![]);
    owing_record(&rig, "n0-t0", 2500, &[("lold:s0", &room(1), "the old line")]);
    owing_record(&rig, "n1-t0", 100, &[("lnew:s0", &room(1), "the newer line"), ("lelse:s0", &room(2), "elsewhere")]);
    rig.run(Never);
    assert!(rig.trace.rows.borrow()[0].1["unknown_sends"][0]["text"] == "the old line", "the older send is unknown");
    assert!(texts(&rig, &room(1)).is_empty(), "the newer line did not go into the room: {:?}", texts(&rig, &room(1)));
    assert_eq!(texts(&rig, &room(2)), ["elsewhere"], "another room's send is not held");
    // She is started, as the poll starts her for the line still owed, and a line wakes her: her turn tells her. Nothing goes in before it.
    rig.mouth.held.borrow_mut().push(line(1, &room(1), META, "hello"));
    rig.run(scripted(false));
    assert!(texts(&rig, &room(1)).is_empty(), "the start that held it goes by: {:?}", texts(&rig, &room(1)));
    rig.run(Never);
    let said = texts(&rig, &room(1));
    assert_eq!(said.len(), 2, "told, so the newer line goes in, and her turn's after it: {said:?}");
    assert_eq!(said[0], "the newer line");
}

/// Soul s7 unwritable-owed-wakes-every-poll. When the record of a send owed cannot be rewritten, the send stays owed in her trace and the
/// poll would start her at every poll for ever: the start fails as an outage, and the failure in her trace is what the poll backs off by.
#[test]
fn t_l3_a_start_that_cannot_rewrite_a_record_it_owes_fails_as_an_outage_the_poll_waits_out() {
    let rig = Rig::new(vec![]);
    owing_record(&rig, "n0-t0", 60, &[("l1:s0", &room(1), "hello")]);
    *rig.trace.fail_key.borrow_mut() = Some("n0-t0".into());
    let Outcome::Failed(why) = rig.run(Never) else { panic!("the start did not fail") };
    assert!(why.contains("not rewritten"), "{why}");
    let records: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
    assert!(crate::projection::owes(&records), "the send is still owed");
    assert_eq!(crate::projection::failed_run(&records).0, 1, "the poll backs off by a failed run: {records:?}");
    assert!(records.last().is_some_and(|last| last["outage"] == true && last.get("strike").is_none()), "an outage, no strike: {records:?}");
}

/// Soul s7 pins-on-new-lines. A send is repeated up to 1800 s after its record and no later (the least a homeserver remembers a transaction);
/// every send of a record past that is unknown, a record's several sends each; and a send past it is unknown even in a room an earlier unknown
/// has held, since it could never be repeated and would be owed for ever.
#[test]
fn t_l3_the_window_is_1800_seconds_and_every_send_past_it_is_unknown_even_in_a_held_room() {
    let rig = Rig::new(vec![]);
    owing_record(&rig, "n0-t0", 2500, &[("la:s0", &room(1), "one"), ("la:s1", &room(1), "two")]);
    owing_record(&rig, "n1-t0", 2000, &[("lb:s0", &room(1), "three")]);
    owing_record(&rig, "n2-t0", 1700, &[("lc:s0", &room(2), "inside")]);
    rig.run(Never);
    let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
    assert_eq!(rows[0]["unknown_sends"].as_array().map(Vec::len), Some(2), "both sends of the record: {}", rows[0]);
    assert_eq!(rows[1]["unknown_sends"].as_array().map(Vec::len), Some(1), "past the window in a held room is unknown, not owed: {}", rows[1]);
    assert!(rows[1].get("owed").is_none() && rows[0].get("owed").is_none(), "nothing past the window stays owed");
    assert!(texts(&rig, &room(1)).is_empty(), "nothing past the window was sent");
    assert_eq!(texts(&rig, &room(2)), ["inside"], "inside the window it is repeated");
}

/// A resend the mouth cannot vouch for (`ResendUnknown`) is unknown: never posted again, recorded in `unknown_sends` with the start's stamp, no newer
/// line goes into its room, and she is told at her next real turn.
#[test]
fn t_l3_a_resend_the_mouth_cannot_vouch_for_is_unknown_holds_its_room_and_is_told() {
    let rig = Rig::new(vec![]);
    owing_record(&rig, "n0-t0", 60, &[("lold:s0", &room(1), "the old line")]);
    owing_record(&rig, "n1-t0", 30, &[("lnew:s0", &room(1), "the newer line")]);
    rig.mouth.resend_unknown.set(true);
    rig.run(Never);
    let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
    assert_eq!(rows[0]["unknown_sends"][0]["text"], "the old line", "{}", rows[0]);
    assert!(rows[0].get("owed").is_none() && rows[0]["refused_sends"] == json!([]) && rows[0]["unknown_sends"][0].get("seq").is_some(), "unknown, neither refused nor owed: {}", rows[0]);
    assert_eq!(rig.mouth.attempts.borrow().len(), 1, "the newer line was not tried in the held room: {:?}", rig.mouth.attempts.borrow());
    assert!(rows[1]["owed"].as_array().is_some_and(|owed| owed.len() == 1), "it stays owed");
    assert!(crate::projection::history(&rows).last_outcome.is_some_and(|last| last["untold"][0]["text"] == "the old line"), "she is told");
}

/// Soul s8 held-send-never-vouched. A send held back behind another's lost answer was never handed to the mouth, so it is not repeated with `resend`,
/// which the mouth vouches for only for an id it reached the PUT with: it goes out as a first send, with its basis, and so does one whose start was killed
/// before its first send. Only the send handed over is repeated. Her later replies in the room go out, none turning unknown behind it.
#[test]
fn t_l3_a_send_never_handed_over_goes_out_as_a_first_send_and_every_later_reply_posts() {
    let rig = Rig::new(vec![]);
    rig.mouth.vouches_attempted.set(true);
    // Her two-line answer: the first send was handed over and its answer lost (the homeserver has it), the second was held back in the stalled room.
    rig.trace.rows.borrow_mut().push(("n0-t0".into(), json!({ "key": "n0-t0", "room": room(1), "held": [], "owed": [
        { "id": "l1:s0", "room": room(1), "text": "one", "handed": true }, { "id": "l1:s1", "room": room(1), "text": "two" }], "posted": [], "refused_sends": [], "edited": [],
        "at": (Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() - Duration::seconds(30)).to_rfc3339() })));
    rig.mouth.txn.borrow_mut().insert("l1:s0".into(), "$ev-0".into());
    rig.mouth.attempts.borrow_mut().push("l1:s0".into());
    // And a start killed before its first send, in another room.
    unhanded_record(&rig, "n1-t0", 20, &[("l2:s0", &room(2), "killed before it went")]);
    rig.run(Never);
    let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
    assert!(rows.iter().all(|record| record.get("unknown_sends").is_none() && record["refused_sends"] == json!([]) && record.get("owed").is_none()), "all settled, none unknown: {rows:?}");
    assert_eq!(rows[0]["posted"].as_array().map(Vec::len), Some(2), "{}", rows[0]);
    let requests = rig.mouth.sent.borrow();
    assert_eq!(requests.iter().map(|request| (request.request_id.as_str(), request.resend, request.basis.is_some())).collect::<Vec<_>>(), [("l1:s1", false, true), ("l2:s0", false, true)], "the unhanded sends went out as first sends with their basis, and the handed one was answered with the original event");
    drop(requests);
    // Her later replies in the room: each posts.
    for turn in 0..2 {
        rig.mouth.held.borrow_mut().push(line(turn + 1, &room(1), META, "next"));
        rig.run(scripted(false));
    }
    assert_eq!(texts(&rig, &room(1)).len(), 3, "the held reply and each later one: {:?}", texts(&rig, &room(1)));
    assert!(rig.trace.rows.borrow().iter().all(|(_, record)| record.get("unknown_sends").is_none()), "no reply turned unknown");
}

/// The mark is written ahead of the attempt: the trace holds the send handed over before the mouth is called, so a start killed after the call repeats it
/// as a resend, which the mouth vouches for. Without the write the send could not be told from one never attempted.
#[test]
fn t_l3_the_mark_is_in_her_trace_before_the_mouth_is_called_and_a_killed_start_repeats_as_a_resend() {
    let rig = Rig::new(vec![]);
    rig.mouth.vouches_attempted.set(true);
    unhanded_record(&rig, "n0-t0", 20, &[("l1:s0", &room(1), "hello")]);
    // One write lands (the mark), then the trace takes no more, as a process killed after the mouth was called: the rewrite after the send never lands.
    rig.trace.allow.set(1);
    rig.log.borrow_mut().clear();
    let Outcome::Failed(_) = rig.run(Never) else { panic!("the rewrite after the send cannot land") };
    assert_eq!(rig.log(), ["trace", "send"], "the mark landed, then the mouth was called");
    assert_eq!(rig.trace.rows.borrow()[0].1["owed"][0]["handed"], true);
    rig.trace.allow.set(usize::MAX);
    rig.run(Never);
    let requests = rig.mouth.sent.borrow();
    assert_eq!(requests.len(), 1, "posted once: the repeat is answered with the original event");
    assert!(rig.trace.rows.borrow()[0].1["unknown_sends"].is_null(), "{}", rig.trace.rows.borrow()[0].1);
    assert_eq!(rig.mouth.attempts.borrow().len(), 2);
    assert!(rig.trace.rows.borrow()[0].1["posted"][0]["event"].is_string());
}

/// Soul s8 sendfailed-before-put-unvouched. A mouth that attempted no PUT (`NotSent`) says the send is certainly not posted: the mark is cleared, the room held,
/// the send stays owed, and it goes out later as a first send, which a mouth that vouches only for what it attempted accepts.
#[test]
fn t_l3_a_send_the_mouth_attempted_nothing_for_goes_out_later_as_a_first_send() {
    let rig = Rig::new(vec![]);
    rig.mouth.vouches_attempted.set(true);
    unhanded_record(&rig, "n0-t0", 20, &[("l1:s0", &room(1), "hello"), ("l1:s1", &room(1), "and more")]);
    rig.mouth.refuse.set(Some(crate::chat_client::Refusal::NotSent));
    rig.run(Never);
    {
        let rows = rig.trace.rows.borrow();
        let owed = rows[0].1["owed"].as_array().expect("still owed");
        assert_eq!(owed.len(), 2, "both stay owed");
        assert!(owed.iter().all(|send| send.get("handed").is_none()), "not handed over: {}", rows[0].1);
        assert!(rows[0].1.get("unknown_sends").is_none() && rows[0].1["refused_sends"] == json!([]), "neither unknown nor refused");
    }
    assert_eq!(rig.mouth.attempts.borrow().len(), 1, "the room is held after it: the second send is not tried");
    rig.mouth.refuse.set(None);
    rig.run(Never);
    let rows = rig.trace.rows.borrow();
    assert!(rows[0].1.get("owed").is_none() && rows[0].1.get("unknown_sends").is_none(), "{}", rows[0].1);
    assert_eq!(rig.mouth.sent.borrow().iter().map(|request| (request.request_id.as_str(), request.resend)).collect::<Vec<_>>(), [("l1:s0", false), ("l1:s1", false)], "both posted as first sends, in order");
}

/// Soul s8 declined-on-resend-told-unsent. A refusal answered to a repeat of a send that was handed over says nothing of the earlier try, which may have
/// posted: it is recorded unknown and she is told so, never that it did not go out. A refusal to a first send stays a refusal.
#[test]
fn t_l3_a_refusal_answered_to_a_resend_is_unknown_and_told_and_to_a_first_send_is_a_refusal() {
    for refusal in [crate::chat_client::Refusal::Brake, crate::chat_client::Refusal::UnknownRoom, crate::chat_client::Refusal::PersonaMismatch, crate::chat_client::Refusal::EmptyText, crate::chat_client::Refusal::RoomMoved] {
        let rig = Rig::new(vec![]);
        owing_record(&rig, "n0-t0", 20, &[("l1:s0", &room(1), "handed over")]);
        unhanded_record(&rig, "n1-t0", 10, &[("l2:s0", &room(2), "never handed")]);
        rig.mouth.refuse.set(Some(refusal));
        rig.run(Never);
        let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
        assert_eq!(rows[0]["unknown_sends"][0]["text"], "handed over", "{}: {}", refusal.name(), rows[0]);
        assert!(rows[0]["refused_sends"] == json!([]) && rows[0].get("owed").is_none(), "{}: not told as unsent: {}", refusal.name(), rows[0]);
        assert_eq!(rows[1]["refused_sends"][0]["refusal"], refusal.name(), "a first send stays refused: {}", rows[1]);
        assert!(rows[1].get("unknown_sends").is_none());
        assert!(crate::projection::history(&rows).last_outcome.is_some_and(|last| last["untold"][0]["text"] == "handed over"), "she is told it is unknown");
    }
}

/// Soul s8 held-send-never-vouched, her DM sequence against a mouth that vouches only for what it attempted. An older send turns unknown, the newer one in
/// its room waits, her turn tells her, and then every later reply in the room posts: none held behind the unknown is repeated as a resend the mouth cannot
/// vouch for, so none turns unknown in its turn.
#[test]
fn t_l3_after_an_unknown_in_her_dm_every_later_reply_posts() {
    let rig = Rig::new(vec![]);
    rig.mouth.vouches_attempted.set(true);
    owing_record(&rig, "n0-t0", 2500, &[("lold:s0", &room(1), "the old line")]);
    owing_record(&rig, "n1-t0", 100, &[("lnew:s0", &room(1), "the newer line"), ("lelse:s0", &room(2), "elsewhere")]);
    rig.mouth.attempts.borrow_mut().extend(["lnew:s0".to_owned(), "lelse:s0".to_owned()]); // both were handed over once, by the start that decided them
    rig.run(Never);
    assert_eq!(texts(&rig, &room(2)), ["elsewhere"], "another room's send is repeated and posts");
    assert!(texts(&rig, &room(1)).is_empty(), "nothing into the room before she is told");
    // A member writes in the room: her turn there tells her, and her reply is held behind the newer line, never handed to the mouth.
    rig.mouth.held.borrow_mut().push(line(1, &room(1), META, "hello"));
    rig.run(scripted(false));
    assert!(texts(&rig, &room(1)).is_empty(), "the start that held it goes by: {:?}", texts(&rig, &room(1)));
    rig.run(Never);
    // And again, a later line and her reply to it.
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "are you there?"));
    rig.run(scripted(false));
    let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
    let said = texts(&rig, &room(1));
    assert_eq!(said.len(), 3, "the newer line, her reply to the first line and her reply to the second: {said:?}");
    assert_eq!(said[0], "the newer line");
    assert_eq!(rows.iter().filter_map(|record| record["unknown_sends"].as_array()).map(Vec::len).sum::<usize>(), 1, "only the old line is unknown: {rows:?}");
    assert!(!crate::projection::owes(&rows), "nothing is owed");
}

/// Soul s8 held-sibling-restart-storm, the record. A send handed over that the mouth cannot vouch for turns unknown and holds its sibling, never handed
/// over, in its room: it stays owed and unmarked, each start tries nothing, until the window ends, and then it is refused as not sent, which is all that is known.
#[test]
fn t_l3_a_held_sibling_stays_owed_unhanded_until_the_window_and_is_then_told_as_not_sent() {
    let rig = Rig::new(vec![]);
    rig.mouth.vouches_attempted.set(true);
    rig.trace.rows.borrow_mut().push(("n0-t0".into(), json!({ "key": "n0-t0", "room": room(1), "held": [], "owed": [
        { "id": "la:s0", "room": room(1), "text": "one", "handed": true }, { "id": "la:s1", "room": room(1), "text": "two" }], "posted": [], "refused_sends": [], "edited": [],
        "at": (Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() - Duration::seconds(60)).to_rfc3339() })));
    for _ in 0..3 {
        rig.run(Never);
        let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
        assert!(crate::projection::owes(&rows), "{}", rows[0]);
        assert_eq!(rows[0]["owed"][0]["text"], "two");
        assert!(rows[0]["owed"][0].get("handed").is_none(), "{}", rows[0]);
    }
    assert!(texts(&rig, &room(1)).is_empty());
    rig.ticks.set(rig.ticks.get() + 1800);
    rig.run(Never);
    let rows: Vec<Value> = rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect();
    assert!(!crate::projection::owes(&rows) && rows[0]["refused_sends"][0]["refusal"] == "not_sent_past_the_window", "{}", rows[0]);
}

/// Soul s10 clock-step-back-loses-untold. The wall clock steps back after a real turn, and a send settled unknown in the start after is stamped by her
/// trace's length, not by the clock: she is still to be told, her room is held until then, and her telling turn tells it once.
#[test]
fn t_l3_an_unknown_settled_after_the_clock_steps_back_is_still_untold_and_holds_its_room() {
    let rig = Rig::new(vec![line(1, &room(2), META, "hi")]);
    rig.ticks.set(5000);
    rig.run(scripted(false));
    rig.ticks.set(200);
    rig.trace.rows.borrow_mut().push(("old".into(), json!({ "key": "old", "room": room(1), "held": [], "owed": [{ "id": "lz:s0", "room": room(1), "text": "ZULU stepped", "handed": true }], "posted": [], "refused_sends": [], "edited": [],
        "at": (Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() - Duration::seconds(3600)).to_rfc3339() })));
    rig.run(Never);
    let rows = |rig: &Rig| rig.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect::<Vec<Value>>();
    assert_eq!(crate::projection::untold_rooms(&rows(&rig)), BTreeSet::from([room(1)]), "the unknown holds its room though the clock is behind her last real turn");
    assert!(crate::projection::history(&rows(&rig)).last_outcome.is_some_and(|last| last["untold"][0]["text"] == "ZULU stepped"), "and she is to be told it");
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "you there?"));
    rig.run(scripted(false));
    assert!(crate::projection::untold_rooms(&rows(&rig)).is_empty(), "her next real turn told it");
    assert!(crate::projection::history(&rows(&rig)).last_outcome.is_some_and(|last| last.get("untold").is_none()), "once");
}

/// Her records are read in the order they were appended, whatever the clock says: a clock that stepped back does not put a newer record first.
#[test]
fn t_l2_her_records_are_read_in_the_order_they_were_appended_though_the_clock_stepped_back() {
    let rows = vec![
        ("n1-t0".to_owned(), json!({ "seq": 4, "at": "2026-11-28T11:00:00Z" })),
        ("n0-t0".to_owned(), json!({ "seq": 3, "at": "2026-11-28T12:00:00Z" })),
        ("n2-t0".to_owned(), json!({ "seq": 5, "at": "2026-11-28T10:00:00Z" })),
        ("old".to_owned(), json!({ "at": "2026-11-28T13:00:00Z" })),
    ];
    assert_eq!(super::ordered(rows).iter().map(|record| record["seq"].as_u64()).collect::<Vec<_>>(), [None, Some(3), Some(4), Some(5)], "a record with no place was written before places were kept, so it is first");
}

/// A start killed after a write ahead still tells her of an unknown the same record held by then: the write carries the stamp the final rewrite would.
#[test]
fn t_l3_a_write_ahead_carries_the_stamp_of_an_unknown_the_record_already_holds() {
    let rig = Rig::new(vec![]);
    rig.mouth.resend_unknown.set(true);
    rig.trace.rows.borrow_mut().push(("n0-t0".into(), json!({ "key": "n0-t0", "room": room(1), "held": [], "owed": [
        { "id": "la:s0", "room": room(1), "text": "one", "handed": true }, { "id": "la:s1", "room": room(2), "text": "two" }], "posted": [], "refused_sends": [], "edited": [],
        "at": (Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() - Duration::seconds(60)).to_rfc3339() })));
    rig.trace.allow.set(1); // the write ahead of the second send lands, and the rewrite after it does not
    let Outcome::Failed(_) = rig.run(Never) else { panic!("the rewrite cannot land") };
    let record = rig.trace.rows.borrow()[0].1.clone();
    assert_eq!(record["unknown_sends"][0]["text"], "one", "{record}");
    assert!(record["unknown_sends"][0]["seq"].is_u64(), "the unknown is told even if the start dies here: {record}");
}
