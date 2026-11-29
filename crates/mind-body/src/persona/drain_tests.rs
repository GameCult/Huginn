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
use crate::projection::harness::tests::{Scripted, control};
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


/// A recorded model that keeps every prompt: the Projector narrates a fixed line and the Persona answers in her inner voice.
#[derive(Clone, Default)]
struct Tally(Rc<RefCell<Vec<String>>>);

impl Model for Tally {
    fn ask(&self, _request_id: &str, _model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        self.0.borrow_mut().push(prompt.to_owned());
        let text = if prompt.starts_with("You are a private Projector.") { "The room is slow and so is he." } else { "He thinks of them and is glad." };
        Ok(Answer { text: text.into(), usage: None })
    }
}

/// A model that fails every call: the line's own failure (`REFUSED`) or the body's (`OUTAGE`).
fn failing(reason: &'static str) -> Flaky {
    Flaky { inner: Scripted::new(|_| String::new()), marker: "", reason }
}

const ANN: &str = "@ann:gamecult.org";
const BO: &str = "@bo:gamecult.org";

fn three_rooms() -> Rig {
    Rig::new(vec![line(1, &room(1), META, "morning, are you there"), line(2, &room(2), ANN, "evening, a question for you"), line(3, &room(3), BO, "night, one more thing")])
}

#[test]
fn t_p1_one_projector_one_persona() {
    let rig = three_rooms();
    let tally = Tally::default();
    assert_eq!(rig.run(tally.clone()), Outcome::Drained { wakes: 1, acked_through: Some(3) });
    let prompts = tally.0.borrow();
    assert_eq!(prompts.len(), 2, "a wake with waking lines in three rooms makes exactly two model calls");
    assert!(prompts[0].starts_with("You are a private Projector."));
    let rows = rig.trace.rows.borrow();
    assert_eq!(rows.len(), 1, "one wake record");
    assert_eq!((rows[0].1["status"].as_str(), rows[0].1["held"].clone()), (Some("completed"), json!(["$e1", "$e2", "$e3"])));
    assert!(rig.mouth.sent.borrow().is_empty(), "nothing is posted until the agent is wired");
}

#[test]
fn t_p1_arrivals_named_not_quoted() {
    let rig = three_rooms();
    let tally = Tally::default();
    rig.run(tally.clone());
    let prompts = tally.0.borrow();
    for other in [room(2), room(3)] {
        assert!(prompts[0].contains(&other), "the Projector's packet names where the arrival was: {other}\n{}", prompts[0]);
    }
    assert!(!prompts[0].contains("evening, a question") && !prompts[0].contains("night, one more"), "the Projector holds none of the other rooms' words:\n{}", prompts[0]);
    for said in ["morning, are you there", "evening, a question for you", "night, one more thing"] {
        assert!(prompts[1].contains(said), "the Persona reads every waking room verbatim: {said}\n{}", prompts[1]);
    }
}

#[test]
fn t_p1_no_drafts_in_prompt() {
    let rig = three_rooms();
    let tally = Tally::default();
    rig.run(tally.clone());
    assert!(tally.0.borrow().iter().all(|prompt| !prompt.contains("typed>")), "no draft markup and no speech form reaches either call");
}

#[test]
fn t_p1_ack_after_completed_wake() {
    let rig = three_rooms();
    assert_eq!(rig.run(failing(REFUSED)), Outcome::Drained { wakes: 1, acked_through: None }, "a failed wake acks nothing");
    assert!(rig.mouth.acks.borrow().is_empty());
    let rows = rig.trace.rows.borrow();
    assert_eq!((rows[0].1["status"].as_str(), rows[0].1["strike"].as_str()), (Some("failed"), Some("$e1")), "the strike is the oldest waking line's");
    drop(rows);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, acked_through: Some(3) }, "the next completed wake acks through the highest held seq");
    assert_eq!(*rig.mouth.acks.borrow(), [3]);
}

#[test]
fn t_p1_strike_then_set_aside() {
    let rig = Rig::new(vec![line(1, &room(1), META, "a line the model refuses")]);
    rig.run(failing(REFUSED));
    rig.run(failing(REFUSED));
    assert!(rig.mouth.acks.borrow().is_empty(), "two failed wakes ack nothing");
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 0, acked_through: Some(1) }, "the third start sets the line aside and acks past it, with no wake");
    assert!(rig.trace.rows.borrow().iter().any(|(_, record)| record["set_aside"][0]["event"] == "$e1"));
}

#[test]
fn t_p1_an_outage_charges_no_strike() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.run(failing(OUTAGE));
    rig.run(failing(OUTAGE));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, acked_through: Some(1) }, "the body's failures never set a line aside");
}
