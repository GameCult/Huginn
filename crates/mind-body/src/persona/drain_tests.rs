//! The drain (map 16.38.2): one start through fake organs. The mouth holds deliveries until they are acked and keeps what was acked; the
//! trace is a list the test reads; the model is recorded.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use std::collections::VecDeque;

use model_connector::{InputItem, StopReason};

use crate::chat_client::{ChatFetchReceipt, ChatFetchRequest, ChatOpenDirectReceipt, ChatOpenDirectRequest, ChatPending, ChatRead, ChatSendReceipt, ChatSendRequest, Form, Refusal};
use crate::control::{ControlWriter, FileSource, SwarmWriter};
use crate::projection::harness::tests::{Scripted, control};
use crate::projection::{Answer, Failed, Heard, PersonaSource, Spent, StepRequest, Stepped, Taken, ToolCall, failed_run, is_wake, put_applied};
use crate::testkit::at;

const META: &str = "@meta:gamecult.org";
const LIBBY: &str = "@libby:gamecult.org";
const ANN: &str = "@ann:gamecult.org";
const BO: &str = "@bo:gamecult.org";
const BASE_MS: u64 = 1_795_867_200_000;

fn room(n: u64) -> String {
    format!("!dm-{n}:gamecult.org")
}

/// A line the mouth holds, the `seq`th: in a direct message from the operator unless `room` is a public one.
fn line(seq: u64, room: &str, sender: &str, text: &str) -> ChatDelivery {
    line_at(seq, room, sender, text, BASE_MS - 120_000 + seq * 1000)
}

fn line_at(seq: u64, room: &str, sender: &str, text: &str, at_unix_ms: u64) -> ChatDelivery {
    ChatDelivery {
        seq,
        room_alias: room.into(),
        room_id: room.into(),
        event_id: format!("$e{seq}"),
        sender: sender.into(),
        sender_display: String::new(),
        text: text.into(),
        at_unix_ms,
        context: vec![],
        mentions: vec![],
        is_direct: room.starts_with('!'),
        image: None,
        basis: None,
        form: Form::Message,
        reply_to: Default::default(),
    }
}

/// The mouth: it holds deliveries until they are acked, and records its sends and acks.
struct FakeMouth {
    held: RefCell<Vec<ChatDelivery>>,
    sent: RefCell<Vec<ChatSendRequest>>,
    acks: RefCell<Vec<u64>>,
    ack_fails: Cell<bool>,
    /// The mouth cannot take a send.
    send_fails: Cell<bool>,
    /// The mouth refuses every send so.
    refuses: Cell<Option<Refusal>>,
    /// The mouth refuses a send whose basis is not the newest event of its room (`Refusal::RoomMoved`), as the real one does.
    strict: Cell<bool>,
    /// The newest event that reached each room.
    newest: RefCell<std::collections::BTreeMap<String, String>>,
    /// Reads of the pending list fail this many more times, once a wake has begun to wait (the first pause).
    pending_fails: Cell<u32>,
    waiting: Cell<bool>,
    log: Log,
}

impl FakeMouth {
    /// A line reaches the mouth.
    fn arrive(&self, delivery: ChatDelivery) {
        self.newest.borrow_mut().insert(delivery.room_alias.clone(), delivery.event_id.clone());
        self.held.borrow_mut().push(delivery);
    }
}

impl Chat for Rc<FakeMouth> {
    fn pending(&self, after: u64) -> Result<ChatPending> {
        if self.waiting.get() && self.pending_fails.get() > 0 {
            self.pending_fails.set(self.pending_fails.get() - 1);
            bail!("the mouth is unreachable");
        }
        Ok(ChatPending { persona: "eureka".into(), deliveries: self.held.borrow().iter().filter(|delivery| delivery.seq > after).cloned().collect(), tail: Some(vec![]), tail_gaps: vec![] })
    }
    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        if self.send_fails.get() {
            bail!("the mouth is unreachable");
        }
        if self.strict.get() && request.basis.as_ref().and_then(|basis| basis.seen_event_id.as_ref()) != self.newest.borrow().get(&request.room_alias) {
            return Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: None, refusal: Some(Refusal::RoomMoved), newer: vec![] });
        }
        self.sent.borrow_mut().push(request.clone());
        self.log.push("send");
        if let Some(refusal) = self.refuses.get() {
            return Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: None, refusal: Some(refusal), newer: vec![] });
        }
        Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: Some("$sent".into()), refusal: None, newer: vec![] })
    }
    fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
        bail!("a drain opens no conversation")
    }
    fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
        bail!("a drain fetches nothing")
    }
    fn redact(&self, _: &crate::chat_client::ChatRedactRequest) -> Result<crate::chat_client::ChatRedactReceipt> {
        bail!("a drain redacts nothing")
    }
    fn kick(&self, _: &crate::chat_client::ChatKickRequest) -> Result<crate::chat_client::ChatKickReceipt> {
        bail!("a drain kicks nothing")
    }
    fn ack(&self, through_seq: u64) -> Result<()> {
        if self.ack_fails.get() {
            bail!("the mouth is unreachable");
        }
        self.acks.borrow_mut().push(through_seq);
        self.log.push("ack");
        self.held.borrow_mut().retain(|delivery| delivery.seq > through_seq);
        Ok(())
    }
    fn read(&self, _: &ChatRead) -> Result<()> {
        bail!("a drain reports no read")
    }
}

/// Her persona document as the mind holds it: a put under the stored `updatedAt` commits, any other is stale. `outside` is a put by
/// Self or Life that lands between her read and her put.
struct FakeStore {
    state: RefCell<Value>,
    puts: RefCell<Vec<Value>>,
    outside: RefCell<Option<Value>>,
    /// The store commits a put, and its reply is lost: the caller sees an error.
    lose_reply: Cell<bool>,
    log: Log,
}

impl FakeStore {
    fn new(state: Value) -> Self {
        Self { state: RefCell::new(state), puts: RefCell::default(), outside: RefCell::default(), lose_reply: Cell::default(), log: Log::default() }
    }
}

impl PersonaSource for Rc<FakeStore> {
    fn persona(&self) -> Result<(Value, String)> {
        Ok((self.state.borrow().clone(), "receipt".into()))
    }
}

impl PersonaStore for Rc<FakeStore> {
    fn put(&self, state: &Value, expected: Option<&str>, _: &str) -> Result<Put> {
        if let Some(outside) = self.outside.borrow_mut().take() {
            *self.state.borrow_mut() = outside;
        }
        if expected != self.state.borrow()["updatedAt"].as_str() {
            return Ok(Put::Stale);
        }
        self.puts.borrow_mut().push(state.clone());
        self.log.push("put");
        *self.state.borrow_mut() = state.clone();
        if self.lose_reply.get() {
            bail!("the reply was lost");
        }
        Ok(Put::Committed)
    }
}

/// The Interpreter's opening: what a call of the Interpreter starts with.
const INTERPRETER: &str = "You are a private Interpreter.";

struct MemTrace {
    rows: RefCell<Vec<(String, Value)>>,
    /// The trace cannot be written (the state directory is full).
    fail: Cell<bool>,
    /// A record whose key ends so cannot be written.
    fail_suffix: RefCell<String>,
    log: Log,
}

impl Trace for Rc<MemTrace> {
    fn record(&self, key: &str, record: &Value) -> Result<()> {
        if self.fail.get() || (!self.fail_suffix.borrow().is_empty() && key.ends_with(self.fail_suffix.borrow().as_str())) {
            bail!("no space left on device");
        }
        let mut rows = self.rows.borrow_mut();
        let kind = if is_wake(record) { "row:wake".to_owned() } else if record.get("turn").is_some() { "row:turn".to_owned() } else { format!("row:{}", record["agent"].as_str().or(record["kind"].as_str()).unwrap_or("other")) };
        self.log.push(&kind);
        match rows.iter_mut().find(|(held, _)| held == key) {
            Some(row) => row.1 = record.clone(),
            None => rows.push((key.to_owned(), record.clone())),
        }
        Ok(())
    }
}

impl TraceView for Rc<MemTrace> {
    fn records(&self) -> Result<Vec<Value>> {
        // The order the live trace gives (`ordered`): by the place each row carries, then its time, never by when it was appended.
        Ok(ordered(self.rows.borrow().iter().cloned()))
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

/// A model that fails the calls whose prompt carries `marker`.
fn poisoned(marker: &'static str, reason: &'static str) -> Flaky {
    Flaky { inner: Scripted::new(|_| "He thinks of them.".into()), marker, reason }
}

/// A model that fails every call: the line's own failure (`REFUSED`) or the body's (`OUTAGE`).
fn failing(reason: &'static str) -> Flaky {
    poisoned("", reason)
}

/// A recorded model that keeps every prompt: the Projector narrates a fixed line and the Persona answers in her inner voice.
#[derive(Clone, Default)]
struct Tally(Rc<RefCell<Vec<String>>>);

impl Model for Tally {
    fn ask(&self, _request_id: &str, _model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        self.0.borrow_mut().push(prompt.to_owned());
        let text = if prompt.starts_with("You are a private Projector.") {
            "The room is slow and so is he."
        } else if prompt.starts_with(INTERPRETER) {
            "{}"
        } else {
            "He thinks of them and is glad."
        };
        Ok(Answer { text: text.into(), usage: None })
    }
}

/// What the organs did, in order: one shared list.
#[derive(Clone, Default)]
struct Log(Rc<RefCell<Vec<String>>>);

impl Log {
    fn push(&self, what: &str) {
        self.0.borrow_mut().push(what.to_owned());
    }

    fn all(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
}

/// A model whose calls are logged by stage.
struct Logged<M> {
    inner: M,
    log: Log,
}

impl<M: Model> Model for Logged<M> {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        let stage = if prompt.starts_with("You are a private Projector.") { "projector" } else if prompt.starts_with(INTERPRETER) { "interpreter" } else { "persona" };
        self.log.push(stage);
        self.inner.ask(request_id, model, prompt, schema)
    }
}

/// Her agent as a script: each call answers the next entry and keeps what it was sent; past the script it ends its turn.
struct Script {
    answers: RefCell<VecDeque<std::result::Result<Stepped, Failed>>>,
    seen: RefCell<Vec<Vec<InputItem>>>,
    log: Log,
}

fn spent() -> Spent {
    Spent { model: "claude-sonnet-5-5".into(), input_tokens: 100, output_tokens: 10, cache_read_tokens: 0, cache_write_tokens: 0, reasoning_tokens: None }
}

/// The agent says `text` in `room`.
fn says(room: &str, text: &str) -> std::result::Result<Stepped, Failed> {
    let call = ToolCall { call_id: format!("say-{text}"), name: "say".into(), arguments: json!({ "room": room, "text": text }).to_string() };
    Ok(Stepped { items: vec![InputItem::ToolCall { call_id: call.call_id.clone(), name: call.name.clone(), arguments: call.arguments.clone() }], text: String::new(), calls: vec![call], stop: StopReason::ToolUse, usage: spent() })
}

impl crate::projection::agent::Steps for Rc<Script> {
    fn step(&self, request: StepRequest<'_>) -> std::result::Result<Stepped, Failed> {
        self.log.push("agent");
        self.seen.borrow_mut().push(request.input.clone());
        self.answers.borrow_mut().pop_front().unwrap_or_else(|| Ok(Stepped { items: vec![InputItem::AssistantText { text: "Done.".into() }], text: "Done.".into(), calls: vec![], stop: StopReason::EndTurn, usage: spent() }))
    }
}

struct Rig {
    mouth: Rc<FakeMouth>,
    trace: Rc<MemTrace>,
    store: Rc<FakeStore>,
    dir: TempDir,
    /// The clock's ticks, kept across starts as a real clock is.
    ticks: Rc<Cell<i64>>,
    /// The room an identity change is posted to, when one is named.
    review: RefCell<Option<String>>,
    /// Her agent's script: each call answers the next; past it, the agent ends its turn.
    agent: Rc<Script>,
    /// What every organ did, in order.
    log: Log,
    /// Lines that reach the mouth while a wake waits, as (the tick at or after which one arrives, the line): delivered by the first pause that
    /// finds the clock there. A tick is a second of the fake clock, which also moves one second per read of it.
    arrivals: Rc<RefCell<Vec<(i64, ChatDelivery)>>>,
    /// Every wait a start asked for, in order.
    pauses: Rc<RefCell<Vec<std::time::Duration>>>,
    /// The day's cap is crossed by someone else's spend the moment a line arrives: a call row the day's sum reads, written by the pause that delivers it.
    crossing: Rc<Cell<bool>>,
}

/// A call row that spends more than any day: written into her trace by whatever else spends from the same cap.
fn crossing_row() -> (String, Value) {
    let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap().to_rfc3339();
    ("seed-cross".into(), json!({ "agent": "call", "at": at, "usage": json!(Spent { input_tokens: 5_000_000, ..spent() }), "seq": 0 }))
}

impl Rig {
    fn new(deliveries: Vec<ChatDelivery>) -> Self {
        let dir = TempDir::new().unwrap();
        ControlWriter::open(dir.path().join("control.cc")).unwrap().set_brake(true, at(0), "op").unwrap();
        SwarmWriter::open(dir.path().join("swarm.cc")).unwrap().set_brake(true, at(0), "op").unwrap();
        let log = Log::default();
        let newest = deliveries.iter().map(|delivery| (delivery.room_alias.clone(), delivery.event_id.clone())).collect();
        let mouth = Rc::new(FakeMouth { held: RefCell::new(deliveries), sent: RefCell::default(), acks: RefCell::default(), ack_fails: Cell::new(false), send_fails: Cell::new(false), refuses: Cell::new(None), strict: Cell::new(false), newest: RefCell::new(newest), pending_fails: Cell::new(0), waiting: Cell::new(false), log: log.clone() });
        let trace = Rc::new(MemTrace { rows: RefCell::default(), fail: Cell::new(false), fail_suffix: RefCell::default(), log: log.clone() });
        let store = FakeStore { log: log.clone(), ..FakeStore::new(control()) };
        let agent = Rc::new(Script { answers: RefCell::default(), seen: RefCell::default(), log: log.clone() });
        Self { mouth, trace, store: Rc::new(store), dir, ticks: Rc::default(), review: RefCell::default(), agent, log, arrivals: Rc::default(), pauses: Rc::default(), crossing: Rc::default() }
    }

    fn run(&self, model: impl Model + 'static) -> Outcome {
        let ticks = self.ticks.clone();
        let (pause_ticks, arrivals, pauses, mouth) = (self.ticks.clone(), self.arrivals.clone(), self.pauses.clone(), self.mouth.clone());
        let (crossing, trace) = (self.crossing.clone(), self.trace.clone());
        let start = || {
            Ok(Start {
                config: Config { rooms: vec!["#minds:gamecult.org".into()], operators: vec![META.into()], minds: vec!["@eureka:gamecult.org".into(), LIBBY.into()], own_sender: "@eureka:gamecult.org".into(), model: "test-model".into(), review_room: self.review.borrow().clone() },
                persona: Box::new(self.store.clone()),
                chat: self.mouth.clone(),
                trace: Box::new(self.trace.clone()),
                addressing: None,
                model: Box::new(Logged { inner: model, log: self.log.clone() }),
                agent: Box::new(self.agent.clone()),
                domain: None,
                reads: None,
                tuning: self.dir.path().join("persona-tuning.toml"),
                session: self.dir.path().join("agent-session.cc"),
                box_socket: self.dir.path().join("box.sock"),
                clock: Box::new(move || {
                    ticks.set(ticks.get() + 1);
                    Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() + Duration::seconds(ticks.get())
                }),
                pause: Box::new(move |wait| {
                    pauses.borrow_mut().push(wait);
                    pause_ticks.set(pause_ticks.get() + i64::try_from(wait.as_secs()).unwrap());
                    let now = pause_ticks.get();
                    let (due, later): (Vec<_>, Vec<_>) = arrivals.borrow_mut().drain(..).partition(|(at, _)| *at <= now);
                    *arrivals.borrow_mut() = later;
                    mouth.waiting.set(true);
                    if crossing.get() && !due.is_empty() {
                        trace.rows.borrow_mut().push(crossing_row());
                    }
                    for (_, line) in due {
                        mouth.arrive(line);
                    }
                }),
            })
        };
        carry(&FileSource::new(self.dir.path().join("control.cc")), &FileSource::new(self.dir.path().join("swarm.cc")), &Slug("eureka".into()), start)
    }

    /// Every row of her trace: the wakes, and the Interpreter's receipts and posts beside them.
    fn all_records(&self) -> Vec<Value> {
        self.trace.rows.borrow().iter().map(|(_, record)| record.clone()).collect()
    }

    /// Her agent's turn rows, oldest first: the rows that hold the lines each turn took.
    fn turns(&self) -> Vec<Value> {
        self.all_records().into_iter().filter(|record| record.get("turn").is_some()).collect()
    }

    /// Her wake records and the rows that set lines aside.
    fn records(&self) -> Vec<Value> {
        self.all_records().into_iter().filter(|record| is_wake(record) || record.get("set_aside").is_some()).collect()
    }

    fn acks(&self) -> Vec<u64> {
        self.mouth.acks.borrow().clone()
    }
}

/// Three direct messages, from the operator and two members: every line wakes her, in three rooms.
fn three_rooms() -> Rig {
    Rig::new(vec![line(1, &room(1), META, "morning, are you there"), line(2, &room(2), ANN, "evening, a question for you"), line(3, &room(3), BO, "night, one more thing")])
}

#[test]
fn t_p1_one_projector_one_persona() {
    let rig = three_rooms();
    let tally = Tally::default();
    assert_eq!(rig.run(tally.clone()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(3) });
    let prompts = tally.0.borrow();
    assert_eq!(prompts.len(), 4, "a wake with waking lines in three rooms makes exactly four model calls: the Projector, the Persona and the Interpreter's two halves");
    assert!(prompts[2].starts_with(INTERPRETER));
    assert!(prompts[0].starts_with("You are a private Projector."));
    let records = rig.records();
    assert_eq!(records.len(), 1, "one wake record");
    assert_eq!((records[0]["status"].as_str(), records[0]["kind"].as_str(), rig.turns()[0]["held"].clone()), (Some("completed"), Some("chat"), json!(["$e1", "$e2", "$e3"])));
    assert_eq!(records[0]["held"], json!([]), "the wake record holds only the lines no turn held");
    assert!(rig.mouth.sent.borrow().is_empty(), "her agent said nothing, so nothing is posted");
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

/// A wake over several rooms that fails cannot say which room failed it: no strike, no ack, and the next wake takes the oldest waking room only,
/// and one room a turn after it, so a failure is found in one room alone.
#[test]
fn t_p1_a_failed_blended_wake_strikes_nothing_and_acks_nothing() {
    let rig = three_rooms();
    assert_eq!(rig.run(failing(REFUSED)), Outcome::Drained { wakes: 1, turns: 0, ended: Some(End::Failed), acked_through: None }, "a failed wake acks nothing");
    assert!(rig.acks().is_empty());
    let records = rig.records();
    assert_eq!(records[0]["status"], "failed");
    assert!(rig.all_records().iter().all(|record| record.get("strike").is_none()), "{:?}", rig.all_records());
    let tally = Tally::default();
    assert_eq!(rig.run(tally.clone()), Outcome::Drained { wakes: 1, turns: 3, ended: Some(End::Idle), acked_through: Some(3) }, "the next wake takes room 1 alone, then each room after it alone");
    let prompts = tally.0.borrow();
    assert!(prompts[1].contains("morning, are you there") && !prompts[1].contains("evening, a question") && !prompts[1].contains("night, one more"), "{}", prompts[1]);
    assert_eq!(rig.records()[1]["rooms"], json!([room(1), room(2), room(3)]));
    assert_eq!(rig.turns().iter().map(|turn| turn["held"].clone()).collect::<Vec<_>>(), [json!(["$e1"]), json!(["$e2"]), json!(["$e3"])], "one room a turn: a failure is found in one room alone");
}

/// Self's rule: a poison line in room B with an innocent older line in room A. The blend fails and strikes nothing; then A is taken alone and
/// completes and B alone is the wake's next turn, which fails: the strike is on that turn's row, on B's line. B alone fails a second time and is
/// set aside. A is never set aside.
#[test]
fn t_p1_a_poison_line_in_one_room_never_sets_an_innocent_room_aside() {
    let rig = Rig::new(vec![line(1, &room(1), META, "an ordinary hello"), line(2, &room(2), META, "POISON arrives")]);
    let refused = || Err(Failed { reason: REFUSED.into(), outage: false, usage: None });
    assert_eq!(rig.run(poisoned("POISON", REFUSED)), Outcome::Drained { wakes: 1, turns: 0, ended: Some(End::Failed), acked_through: None }, "the blend fails");
    rig.agent.answers.borrow_mut().extend([Ok(Stepped { items: vec![InputItem::AssistantText { text: "Done.".into() }], text: "Done.".into(), calls: vec![], stop: StopReason::EndTurn, usage: spent() }), refused()]);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::Failed), acked_through: Some(1) }, "room A alone completes, and is acked; room B alone fails: the first strike");
    rig.agent.answers.borrow_mut().push_back(refused());
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Failed), acked_through: None }, "room B alone fails: the second strike");
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 0, turns: 0, ended: None, acked_through: Some(2) }, "the poison line is set aside and acked past");
    let records = rig.all_records();
    let strikes: Vec<&Value> = records.iter().filter_map(|record| record.get("strike")).collect();
    assert_eq!(strikes, [&json!("$e2"), &json!("$e2")], "{records:?}");
    let aside: Vec<&Value> = records.iter().flat_map(|record| record["set_aside"].as_array().into_iter().flatten()).map(|line| &line["event"]).collect();
    assert_eq!(aside, [&json!("$e2")], "only the poison line is set aside");
    assert_eq!(rig.acks(), [1, 2]);
}

#[test]
fn t_p1_strike_then_set_aside() {
    let rig = Rig::new(vec![line(1, &room(1), META, "a line the model refuses")]);
    rig.run(failing(REFUSED));
    rig.run(failing(REFUSED));
    assert!(rig.acks().is_empty(), "two failed wakes ack nothing");
    assert_eq!(rig.records().iter().map(|record| record["strike"].clone()).collect::<Vec<_>>(), [json!("$e1"), json!("$e1")], "a failure in a wake over one room strikes its oldest line");
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 0, turns: 0, ended: None, acked_through: Some(1) }, "the third start sets the line aside and acks past it, with no wake");
    assert!(rig.records().iter().any(|record| record["set_aside"][0]["event"] == "$e1"));
}

/// A line set aside is acked past before the wake, so the wake reads its room without it: the later line of the room is answered in the same start.
#[test]
fn t_p1_a_set_aside_line_is_acked_before_the_wake_reads_the_room() {
    let rig = Rig::new(vec![line(1, &room(1), META, "a line the model refuses"), line(2, &room(1), META, "a fine second line")]);
    rig.run(failing(REFUSED));
    rig.run(failing(REFUSED));
    let tally = Tally::default();
    assert_eq!(rig.run(tally.clone()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(2) });
    assert_eq!(rig.acks(), [1, 2], "past the set-aside line first, then the wake's");
    assert_eq!(rig.records().last().unwrap()["status"], "completed");
    assert!(tally.0.borrow()[1].contains("a fine second line"));
}

#[test]
fn t_p1_an_outage_charges_no_strike() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.run(failing(OUTAGE));
    rig.run(failing(OUTAGE));
    let records = rig.records();
    assert!(records.iter().all(|record| record["outage"] == true && record.get("strike").is_none()), "{records:?}");
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) }, "the body's failures never set a line aside");
}

/// A failed wake acks nothing, not even the lines of rooms nobody is waiting in that sit below the line it was waking on.
#[test]
fn t_p1_a_failed_wake_acks_no_line_below_the_waking_one() {
    let rig = Rig::new(vec![line(1, "#minds:gamecult.org", LIBBY, "status: green"), line(2, &room(1), META, "a line the model refuses")]);
    assert_eq!(rig.run(failing(REFUSED)), Outcome::Drained { wakes: 1, turns: 0, ended: Some(End::Failed), acked_through: None });
    assert!(rig.acks().is_empty());
}

/// A line her trace holds decided is not woken for again though the mouth still holds it (the ack failed): the next start only acks.
#[test]
fn t_p1_a_decided_line_is_not_woken_for_again() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello"), line(2, &room(2), META, "and hello")]);
    rig.mouth.ack_fails.set(true);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: None }, "the wake completed, its ack did not");
    rig.mouth.ack_fails.set(false);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 0, turns: 0, ended: None, acked_through: Some(2) }, "no second wake for lines held by a completed one");
    assert_eq!(rig.records().len(), 1);
}

/// Two lines in one room and one in another: the wake's rooms are the two, once each, oldest waking line first.
#[test]
fn t_p1_each_waking_room_is_named_once() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first"), line(2, &room(1), META, "second"), line(3, &room(2), META, "third")]);
    rig.run(Tally::default());
    assert_eq!(rig.records()[0]["rooms"], json!([room(1), room(2)]));
}

/// The record holds the lines of the wake's rooms, and no line of a room that did not wake her.
#[test]
fn t_p1_a_wake_holds_only_its_own_rooms_lines() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello"), line(2, "#minds:gamecult.org", LIBBY, "status: green")]);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(2) }, "the other room's line is cleaned up behind her");
    assert_eq!(rig.turns()[0]["held"], json!(["$e1"]));
}

/// A start no line woke is the beat's, and says so; a record it cannot write acks nothing.
#[test]
fn t_p1_a_start_no_line_woke_is_a_beat() {
    let rig = Rig::new(vec![line(1, "#minds:gamecult.org", LIBBY, "status: green")]);
    rig.trace.fail.set(true);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Failed), acked_through: None }, "the record did not land, so nothing is acked");
    assert!(rig.acks().is_empty());
    rig.trace.fail.set(false);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) });
    assert_eq!(rig.records()[0]["kind"], "beat");
}

/// What she was not shown is neither held nor acked: of a long room elsewhere, the oldest lines the page had no room for stay in the mouth, and
/// the start after this one wakes for them.
#[test]
fn t_p1_lines_the_page_had_no_room_for_are_not_held_or_acked() {
    let mut lines = vec![line(1, &room(1), META, "the turn's room")];
    lines.extend((2..=61).map(|seq| line(seq, &room(2), META, &format!("line {seq} of a long talk elsewhere, said at some length so that the page fills"))));
    let rig = Rig::new(lines);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::Idle), acked_through: Some(61) }, "the lines the page had no room for are the wake's second turn, and are acked behind it");
    let held = |turn: usize| -> Vec<String> { rig.turns()[turn]["held"].as_array().unwrap().iter().map(|event| event.as_str().unwrap().to_owned()).collect() };
    assert!(held(0).contains(&"$e1".to_owned()) && held(0).contains(&"$e61".to_owned()), "{:?}", held(0));
    assert!(!held(0).contains(&"$e2".to_owned()) && held(0).len() < 61, "the oldest of the long room were not shown, so the first turn does not hold them: {:?}", held(0));
    assert!(held(1).contains(&"$e2".to_owned()) && held(0).len() + held(1).len() == 61, "the second turn holds exactly what the first did not: {:?}", held(1));
    assert_eq!(rig.acks().first().copied(), Some(1), "the first turn's ack stops below the oldest line she was not shown");
}

/// The other rooms' lines are read in the order they were said, whatever order the mouth delivered them in.
#[test]
fn t_p1_other_rooms_are_read_in_the_order_they_were_said() {
    let rig = Rig::new(vec![line(1, &room(1), META, "the turn's room"), line_at(2, &room(2), META, "SAID-LAST", BASE_MS - 30_000), line_at(3, &room(3), META, "SAID-FIRST", BASE_MS - 100_000)]);
    let tally = Tally::default();
    rig.run(tally.clone());
    let prompt = tally.0.borrow()[1].clone();
    let (first, last) = (prompt.find("SAID-FIRST").unwrap(), prompt.find("SAID-LAST").unwrap());
    assert!(prompt.contains("Also, in other rooms:") && first < last, "{prompt}");
}

/// A notice in another waking room is no line that is shown to her: it does not hold the ack behind it.
#[test]
fn t_p1_a_notice_in_another_room_does_not_hold_the_ack() {
    let mut notice = line(3, &room(2), META, "a notice");
    notice.form = Form::Notice;
    let rig = Rig::new(vec![line(1, &room(1), META, "hello"), line(2, &room(2), META, "and hello"), notice, line(4, &room(1), META, "once more")]);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(4) });
}

/// Soul s2 turn-room-overflow-held: a turn room too long for the page tells her how many lines said to her it left out, and every line the
/// turn holds is acked, once, in one ack that reaches the newest of them.
#[test]
fn t_p1_an_overflowed_turn_room_tells_her_the_count_and_acks_every_held_line_once() {
    let lines: Vec<ChatDelivery> = (1..=200).map(|seq| line(seq, &room(1), META, &format!("line {seq} {}", "z".repeat(3990)))).collect();
    let rig = Rig::new(lines);
    let tally = Tally::default();
    assert!(matches!(rig.run(tally.clone()), Outcome::Drained { wakes: 1, .. }));
    let prompt = tally.0.borrow()[1].clone();
    let told: usize = prompt.split("(").find_map(|part| part.split_once(" more said to ").map(|(n, _)| n.trim().parse().unwrap())).expect("she is told the count");
    let held: Vec<u64> = rig.turns()[0]["held"].as_array().unwrap().iter().map(|event| event.as_str().unwrap().trim_start_matches("$e").parse().unwrap()).collect();
    assert!(told > 0 && told < 200, "{told}");
    let acks = rig.acks();
    assert_eq!(held.iter().copied().collect::<std::collections::BTreeSet<u64>>(), (1..=200).collect(), "the turn room's every event is held");
    assert_eq!(acks.last().copied(), Some(200), "the ack reaches the 200th event");
    let mut once = acks.clone();
    once.sort_unstable();
    once.dedup();
    assert_eq!(once, acks, "each ack is made once, in order: {acks:?}");
    assert_eq!(acks.last().copied(), held.iter().max().copied(), "the ack reaches the newest line the turn holds");
    assert!(held.iter().all(|seq| acks.last().is_some_and(|last| seq <= last)), "every held line is acked: {held:?}");
}

/// A recorded model whose Interpreter answers `deltas`.
struct Interprets(&'static str);

impl Model for Interprets {
    fn ask(&self, _request_id: &str, _model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        let text = if prompt.starts_with("You are a private Projector.") {
            "The room is slow and so is he."
        } else if prompt.starts_with(INTERPRETER) {
            self.0
        } else {
            "He thinks of them and is glad."
        };
        Ok(Answer { text: text.into(), usage: None })
    }
}

fn rows<'a>(records: &'a [Value], kind: &str) -> Vec<&'a Value> {
    records.iter().filter(|record| record["kind"] == kind).collect()
}

const MOVES: &str = r#"{"notes":{"remember":[{"text":"Tobiah thinks the room is slow today.","importance":0.4}]},"people":{"bonds":[{"person":"operator","trust":"up"}]},"feeling":{"feelings":[{"name":"calm","strength":0.5}]}}"#;

/// One wake, one Interpreter call, one put, one receipt: the deltas land bounded, and the lines are acked.
#[test]
fn t_p2_one_call_one_put_one_receipt() {
    let rig = three_rooms();
    assert_eq!(rig.run(Interprets(MOVES)), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(3) });
    let state = {
        let puts = rig.store.puts.borrow();
        assert_eq!(puts.len(), 1, "one put a wake");
        puts[0].clone()
    };
    assert_eq!(state["thoughtMemory"]["shortTerm"].as_array().unwrap().len(), 1);
    assert_eq!(state["affect"]["moodDimensions"][0]["value"].as_f64(), Some(0.35), "a feeling rises at most 0.35");
    let operator = state["affect"]["socialBonds"].as_array().unwrap().iter().find(|bond| bond["object"]["id"] == "operator").unwrap();
    assert!((operator["trust"].as_f64().unwrap() - (control()["affect"]["socialBonds"][1]["trust"].as_f64().unwrap() + 0.08)).abs() < 1e-9);
    assert!(state["updatedAt"].as_str().unwrap() > control()["updatedAt"].as_str().unwrap(), "stamped later than what she was read at (P5)");
    let records = rig.all_records();
    let receipts = rows(&records, "interpreter");
    assert_eq!((receipts.len(), receipts[0]["status"].as_str(), receipts[0]["put"].as_str()), (1, Some("ok"), Some("committed")));
    assert_eq!(receipts[0]["applied"].as_array().unwrap().len(), 3);
    assert!(rig.mouth.sent.borrow().is_empty(), "no identity changed, so nothing is posted");
    // The receipt is a row beside the wake, never a wake of its own.
    assert_eq!(records.iter().filter(|record| is_wake(record)).count(), 1);
}

/// A call that answers nothing usable moves nothing, puts nothing, is receipted as an error, and does not undo the wake.
#[test]
fn t_p2_a_failed_call_puts_nothing_and_the_wake_still_decides_its_lines() {
    let rig = three_rooms();
    assert_eq!(rig.run(Interprets("this is not the contract")), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(3) });
    assert!(rig.store.puts.borrow().is_empty());
    let records = rig.all_records();
    let receipt = rows(&records, "interpreter")[0];
    assert_eq!((receipt["status"].as_str(), receipt["put"].as_str(), receipt["put_refused"].clone()), (Some("error"), Some("none"), json!(true)));
    let told = history(&records).told;
    assert!(told.len() == 1 && told[0]["kind"] == "interpreter" && told[0]["status"] == "error", "her next wake is told her state was not kept: {told:?}");
}

/// T-P2: a publicName change is put, and the drain posts the diff to the review room, recorded first as an identity_diff row; with no review room none is made.
#[test]
fn t_p2_identity_diff_is_posted_to_the_review_room() {
    const RENAME: &str = r#"{"self":{"identity":{"publicName":"Tobiah of the River"}}}"#;
    let rig = three_rooms();
    *rig.review.borrow_mut() = Some("#review:gamecult.org".into());
    rig.run(Interprets(RENAME));
    assert_eq!(rig.store.puts.borrow()[0]["publicName"], "Tobiah of the River");
    let sent = rig.mouth.sent.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].room_alias, "#review:gamecult.org");
    assert!(sent[0].text.contains("publicName") && sent[0].text.contains("Tobiah Fenn") && sent[0].text.contains("Tobiah of the River"), "{}", sent[0].text);
    let records = rig.all_records();
    let diff = rows(&records, "identity_diff");
    assert_eq!((diff.len(), diff[0]["status"].as_str(), diff[0]["event"].as_str(), diff[0]["request_id"].as_str()), (1, Some("posted"), Some("$sent"), Some(sent[0].request_id.as_str())));
    // No room named: the change is refused, nothing is put for it and nothing is posted.
    let rig = three_rooms();
    rig.run(Interprets(RENAME));
    assert!(rig.mouth.sent.borrow().is_empty());
    assert_eq!(rig.store.puts.borrow()[0]["publicName"], "Tobiah Fenn");
    assert_eq!(rows(&rig.all_records(), "interpreter")[0]["refused"][0]["reason"], "no_review_room");
    assert!(rows(&rig.all_records(), "identity_diff").is_empty());
}

/// An identity change whose record cannot be written first is never put.
#[test]
fn t_p2_identity_is_never_put_unrecorded() {
    const RENAME: &str = r#"{"self":{"identity":{"publicName":"Tobiah of the River"}}}"#;
    let rig = three_rooms();
    *rig.review.borrow_mut() = Some("#review:gamecult.org".into());
    *rig.trace.fail_suffix.borrow_mut() = "-d".into();
    rig.run(Interprets(RENAME));
    assert!(rig.store.puts.borrow().is_empty(), "no diff on record, no put");
    assert!(rig.mouth.sent.borrow().is_empty());
}

/// A put that landed whose post failed is posted by the next wake under the same request id, and once.
#[test]
fn t_p2_identity_post_is_retried_next_wake() {
    const RENAME: &str = r#"{"self":{"identity":{"publicName":"Tobiah of the River"}}}"#;
    let rig = three_rooms();
    *rig.review.borrow_mut() = Some("#review:gamecult.org".into());
    rig.mouth.send_fails.set(true);
    rig.run(Interprets(RENAME));
    assert_eq!(rig.store.puts.borrow()[0]["publicName"], "Tobiah of the River", "the put landed");
    assert!(rig.mouth.sent.borrow().is_empty());
    let records = rig.all_records();
    let (status, id) = (rows(&records, "identity_diff")[0]["status"].clone(), rows(&records, "identity_diff")[0]["request_id"].clone());
    assert_eq!(status, "landed");
    rig.mouth.send_fails.set(false);
    rig.run(Interprets(RENAME));
    let sent = rig.mouth.sent.borrow();
    assert_eq!((sent.len(), json!(sent[0].request_id)), (1, id), "posted by the next wake under the stable id");
    assert_eq!(rows(&rig.all_records(), "identity_diff")[0]["status"], "posted");
    drop(sent);
    rig.run(Interprets(RENAME));
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "a posted record is never posted again");
}

/// A put the store committed but whose reply was lost leaves its identity record pending, and the next wake posts it from her state (finding put-error-voids-diff).
#[test]
fn t_s1_a_lost_put_reply_leaves_the_identity_record_pending() {
    const RENAME: &str = r#"{"self":{"identity":{"publicName":"Tobiah of the River"}}}"#;
    let rig = three_rooms();
    *rig.review.borrow_mut() = Some("#review:gamecult.org".into());
    rig.store.lose_reply.set(true);
    rig.run(Interprets(RENAME));
    assert_eq!(rig.store.puts.borrow()[0]["publicName"], "Tobiah of the River", "the store committed");
    let records = rig.all_records();
    assert_eq!((rows(&records, "interpreter")[0]["status"].clone(), rows(&records, "identity_diff")[0]["status"].clone()), (json!("error"), json!("pending")), "the record is not voided");
    assert!(rig.mouth.sent.borrow().is_empty());
    rig.store.lose_reply.set(false);
    rig.run(Tally::default());
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "the next wake posts it, her state holding the change");
    assert_eq!(rows(&rig.all_records(), "identity_diff")[0]["status"], "posted");
}

/// A crash between the write-ahead and the put's outcome: the next wake posts what her state holds and voids what it does not.
#[test]
fn t_p2_a_pending_identity_record_is_settled_by_her_state() {
    let diff = |key: &str, after: &str| json!({ "kind": "identity_diff", "key": key, "seq": 9, "status": "pending", "request_id": format!("identity-{key}"), "room": "#review:gamecult.org", "text": "changed", "diffs": [{ "field": "publicName", "before": "Tobiah Fenn", "after": after }], "event": null });
    let rig = three_rooms();
    *rig.review.borrow_mut() = Some("#review:gamecult.org".into());
    rig.trace.record("n0-d-a", &diff("n0-d-a", "Tobiah Fenn")).unwrap();
    rig.trace.record("n0-d-b", &diff("n0-d-b", "Never Put")).unwrap();
    rig.run(Tally::default());
    let records = rig.all_records();
    let status = |key: &str| rig.trace.rows.borrow().iter().find(|(held, _)| held == key).unwrap().1["status"].clone();
    assert_eq!((status("n0-d-a"), status("n0-d-b")), (json!("posted"), json!("void")));
    assert_eq!(rig.mouth.sent.borrow().len(), 1);
    assert!(rows(&records, "identity_diff").len() == 2);
}

/// T-P2: Self's put between her read and her put survives, and her deltas are applied on top of it.
#[test]
fn t_p2_stale_reapply_keeps_outside_put() {
    let rig = three_rooms();
    let mut outside = control();
    outside["publicDescription"] = json!("Described by Self while she was thinking.");
    outside["updatedAt"] = json!("2026-11-21T09:00:00Z");
    *rig.store.outside.borrow_mut() = Some(outside);
    rig.run(Interprets(MOVES));
    let puts = rig.store.puts.borrow();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["publicDescription"], "Described by Self while she was thinking.");
    assert_eq!(puts[0]["thoughtMemory"]["shortTerm"].as_array().unwrap().len(), 1, "her deltas were applied on the state as it stood");
    assert_eq!(rows(&rig.all_records(), "interpreter")[0]["put"], "stale_reapplied");
}

/// T-P2: a state the schema refuses is never put, and the receipt says error.
#[test]
fn t_p2_schema_refusal_no_put() {
    let store = Rc::new(FakeStore::new(control()));
    let mut read = control();
    read["notInTheSchema"] = json!(true);
    let heard = Heard::default();
    let deltas = Default::default();
    let slug = Slug("eureka".into());
    let taken = Taken { deltas: &deltas, heard: &heard, instance: &slug };
    let missed = put_applied(&store, &read, &taken, "w1", at(0), &|| at(1), &|_| Ok(())).err().expect("the schema refuses it");
    assert!(missed.why.contains("schema"), "{}", missed.why);
    assert!(store.puts.borrow().is_empty());
}

// ---------------------------------------------------------------------------------------------
// A2: the wake runs its four stages in order, and her agent's acts are told to her once.

/// One wake: the Projector, the Persona, her agent's calls and what they did, the turn row, then the ack of its lines, then the Interpreter's put
/// and receipt and the wake record, in that order, and in that order in her trace.
#[test]
fn t_a2_order() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "Morning. I am here."));
    assert_eq!(rig.run(Interprets(MOVES)), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) });
    let log = rig.log.all();
    let first = |what: &str| log.iter().position(|done| done == what).unwrap_or_else(|| panic!("{what} never happened: {log:?}"));
    let last = |what: &str| log.iter().rposition(|done| done == what).unwrap();
    let order = [first("projector"), first("persona"), first("agent"), first("row:say"), first("send"), last("row:receipt"), first("row:turn"), first("ack"), first("interpreter"), first("put"), first("row:interpreter"), first("row:wake")];
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?} in {log:?}");
    let sent = rig.mouth.sent.borrow();
    assert_eq!((sent.len(), sent[0].text.as_str(), sent[0].room_alias.as_str()), (1, "Morning. I am here.", room(1).as_str()));
    // Her trace holds them in the same order, each at its own place.
    let records = rig.all_records();
    let seq = |found: &dyn Fn(&Value) -> bool| records.iter().find(|record| found(record)).and_then(|record| record["seq"].as_u64()).unwrap();
    let (interpreter, say, turn, wake) = (seq(&|record| record["kind"] == "interpreter"), seq(&|record| record["agent"] == "say"), seq(&|record| record.get("turn").is_some()), seq(&|record| is_wake(record)));
    assert!(say < turn && turn < interpreter && interpreter < wake, "{records:?}");
    let places: Vec<u64> = records.iter().filter_map(|record| record["seq"].as_u64()).collect();
    assert_eq!(places, (0..records.len() as u64).collect::<Vec<_>>(), "no two rows hold one place");
    assert_eq!(records.iter().find(|record| record["agent"] == "say").unwrap()["status"], "ok");
}

/// Her agent's failed turn runs no Interpreter: the retry that completes puts her state once, not once per attempt.
#[test]
fn t_a2_a_retried_wake_puts_her_state_once() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    rig.agent.answers.borrow_mut().push_back(Err(Failed { reason: "the provider failed the call: RateLimited".into(), outage: true, usage: None }));
    assert_eq!(rig.run(Interprets(MOVES)), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Failed), acked_through: None });
    assert!(rig.store.puts.borrow().is_empty(), "no put behind a failed agent turn");
    assert!(rows(&rig.all_records(), "interpreter").is_empty(), "and no receipt");
    assert_eq!(rig.run(Interprets(MOVES)), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) });
    let puts = rig.store.puts.borrow();
    assert_eq!(puts.len(), 1, "one put across both wakes");
    assert_eq!(puts[0]["thoughtMemory"]["shortTerm"].as_array().unwrap().len(), 1, "one note from the one line");
    assert_eq!(rows(&rig.all_records(), "interpreter").len(), 1);
}

/// An Interpreter that fails after her agent acted fails nothing: the wake is recorded, its lines acked, her agent is not called again,
/// and the receipt says error.
#[test]
fn t_a2_an_interpreter_failure_after_the_agent_acted_fails_nothing() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "Morning. I am here."));
    assert_eq!(rig.run(poisoned(INTERPRETER, OUTAGE)), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) });
    let records = rig.all_records();
    assert_eq!(records.iter().filter(|record| is_wake(record)).map(|record| record["status"].clone()).collect::<Vec<_>>(), vec![json!("completed")]);
    let receipt = rows(&records, "interpreter")[0];
    assert_eq!((receipt["status"].as_str(), receipt["put"].as_str()), (Some("error"), Some("none")), "{receipt}");
    assert!(rig.store.puts.borrow().is_empty());
    let control = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    control.agent.answers.borrow_mut().push_back(says(&room(1), "Morning. I am here."));
    control.run(Interprets(MOVES));
    assert_eq!((rig.agent.seen.borrow().len(), rig.mouth.sent.borrow().len(), rig.acks()), (control.agent.seen.borrow().len(), 1, vec![1]), "her agent took the one turn a wake takes and spoke once");
}

/// A say the mouth refused is told at her next wake, to her and to her agent, and not at the one after.
#[test]
fn t_a2_told_once() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    rig.mouth.refuses.set(Some(Refusal::RoomMoved));
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "QUIETLINE"));
    rig.run(Tally::default());
    rig.mouth.refuses.set(None);
    let persona = |tally: &Tally| tally.0.borrow().iter().find(|prompt| !prompt.starts_with("You are a private Projector.") && !prompt.starts_with(INTERPRETER)).cloned().unwrap();
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "still there?"));
    let second = Tally::default();
    rig.run(second.clone());
    let told = persona(&second);
    assert!(told.contains("QUIETLINE") && told.contains("did not go out"), "her next wake is told: {told}");
    let agent_input = format!("{:?}", rig.agent.seen.borrow().last().unwrap());
    assert!(agent_input.contains("QUIETLINE") && agent_input.contains("did not go out"), "and so is her agent: {agent_input}");
    rig.mouth.held.borrow_mut().push(line(3, &room(1), META, "hello again"));
    let third = Tally::default();
    rig.run(third.clone());
    assert!(!persona(&third).contains("QUIETLINE"), "and not the wake after: {}", persona(&third));
}

/// Her agent's outage is no strike and acks nothing; her agent's own failure in a wake over one room strikes its line.
#[test]
fn t_a2_an_agent_outage_strikes_nothing() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    rig.agent.answers.borrow_mut().push_back(Err(Failed { reason: "the provider failed the call: Authentication".into(), outage: true, usage: None }));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Failed), acked_through: None });
    let records = rig.records();
    assert_eq!((records[0]["status"].as_str(), records[0]["outage"].clone(), rig.turns()[0]["outage"].clone()), (Some("failed"), json!(true), json!(true)), "the wake and its turn say outage: {records:?}");
    assert!(rig.all_records().iter().all(|record| record.get("strike").is_none()), "an outage strikes nothing");
    rig.agent.answers.borrow_mut().push_back(Err(Failed { reason: "the agent's turn ended early: Refusal".into(), outage: false, usage: None }));
    rig.run(Tally::default());
    assert_eq!(rig.turns()[1]["strike"], "$e1", "the turn strikes its line");
    let strikes = rig.all_records().iter().filter(|record| record.get("strike").is_some()).count();
    assert_eq!(strikes, 1, "and the wake record does not strike it again: {:?}", rig.all_records());
    assert!(rig.acks().is_empty());
}

/// A ledger row for a call that cost more than the day's cap, dated at the clock's day.
fn spend_the_day(rig: &Rig) {
    let usage = json!(Spent { input_tokens: 5_000_000, ..spent() });
    let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap().to_rfc3339();
    rig.trace.rows.borrow_mut().push(("seed-g0".into(), json!({ "agent": "call", "at": at, "usage": usage, "seq": 0 })));
}

/// The organs a start called, from the log.
fn organ_calls(rig: &Rig) -> Vec<String> {
    rig.log.all().into_iter().filter(|what| matches!(what.as_str(), "projector" | "persona" | "agent" | "interpreter")).collect()
}

/// Ruling persona-day-cap-behaviour (hold-agent-only): a Persona whose agent has spent its day's cap does not wake. No organ is called, no
/// wake is recorded, the lines that would have woken her stay unacked, and each held start appends its own row.
#[test]
fn t_h3_cap_holds_lines() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    spend_the_day(&rig);
    let Outcome::Held { until } = rig.run(Tally::default()) else { panic!("held") };
    assert_eq!(until, Utc.timestamp_opt(1_795_910_400, 0).unwrap(), "the next UTC midnight");
    assert_eq!(organ_calls(&rig), Vec::<String>::new(), "no Projector, Persona, agent or Interpreter call");
    assert!(rig.acks().is_empty(), "the line she owes a wake is not acked: {:?}", rig.acks());
    let held = |rig: &Rig| rig.all_records().into_iter().filter(|row| row["held_by"] == "day_cap").collect::<Vec<_>>();
    let rows = held(&rig);
    assert_eq!((rows.len(), rows[0]["cap"].as_f64()), (1, Some(3.0)), "{rows:?}");
    assert!(rows[0]["spent"].as_f64().unwrap() >= 3.0);
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }), "a second start the same day holds as well");
    let rows = held(&rig);
    assert_eq!(rows.len(), 2, "and appends its own row, rewriting none: {rows:?}");
    assert_ne!(rows[0]["seq"], rows[1]["seq"], "each at its own place");
    assert!(rig.records().is_empty(), "no wake record");
    assert!(rig.all_records().iter().all(|row| row["agent"] != "receipt" && row["kind"] != "cap"), "no cap receipt from a start that never woke: {:?}", rig.all_records());
    assert!(rig.mouth.sent.borrow().is_empty());
}

/// Soul s4 second-hold-keeps-stale-seq: the trace is read in the order the live one gives (by place, then time), and a start held after a
/// completed wake sorts after it. Hold, completed wake, hold, hold on one day is a run of two held starts, and the poll backs off by them;
/// a hold row kept at its first place would sort before the wake and make the run none.
#[test]
fn t_h5_a_start_held_after_a_completed_wake_counts_in_the_run() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    spend_the_day(&rig);
    let cap = |usd: f64| std::fs::write(rig.dir.path().join("persona-tuning.toml"), format!("[agent]\nday_usd = {usd:?}\n")).unwrap();
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }));
    cap(50.0);
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "I am here."));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) }, "the raised cap wakes her");
    cap(3.0);
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "and again"));
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }));
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }));
    let trace = rig.trace.records().unwrap();
    let last_hold = trace.iter().rev().find(|row| row["held_by"] == "day_cap").unwrap();
    let now: DateTime<Utc> = last_hold["at"].as_str().unwrap().parse().unwrap();
    assert_eq!(failed_run(&trace, now), (2, Some(now)), "the two holds after the wake: {trace:?}");
    assert_eq!(trace.iter().filter(|row| row["held_by"] == "day_cap").count(), 3, "every held start has its own row");
}

/// Soul s4 rollover-delayed-by-old-hold: the cap resets at the UTC midnight, so the holds of yesterday are no evidence today.
#[test]
fn t_h5_yesterdays_holds_do_not_cool_today() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    spend_the_day(&rig);
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }));
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }));
    let trace = rig.trace.records().unwrap();
    let today: DateTime<Utc> = trace.last().unwrap()["at"].as_str().unwrap().parse().unwrap();
    assert_eq!(failed_run(&trace, today).0, 2);
    assert_eq!(failed_run(&trace, today + Duration::days(1)), (0, None), "the next day starts clean");
}

/// The same trace once the UTC day has rolled over: the held line wakes her, is answered and is acked, with no new message.
#[test]
fn t_h3_rollover_wakes_held_lines() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    spend_the_day(&rig);
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }));
    rig.ticks.set(43_200 + 60);
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "good morning"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) });
    assert_eq!(organ_calls(&rig), ["projector", "persona", "agent", "agent", "interpreter", "interpreter"].map(str::to_owned), "the day's spend counts from nothing");
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "she answered it");
    assert_eq!(rig.records().len(), 1);
}

/// A day whose spend is exactly the cap is spent: the drain holds her, calls no organ and acks nothing. The cap is set to the price of
/// the one call her ledger holds, so the comparison meets its boundary.
#[test]
fn t_h4_a_day_spent_to_exactly_the_cap_holds() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    spend_the_day(&rig);
    let tuning = rig.dir.path().join("persona-tuning.toml");
    let now = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap();
    let cap = day_usd(&rig.all_records(), now, &load_tuning(&tuning).unwrap().tuning.agent);
    std::fs::write(&tuning, format!("[agent]\nday_usd = {cap:?}\n")).unwrap();
    assert_eq!(day_usd(&rig.all_records(), now, &load_tuning(&tuning).unwrap().tuning.agent), cap);
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }), "spend == day_usd holds");
    assert_eq!(organ_calls(&rig), Vec::<String>::new());
    assert!(rig.acks().is_empty());
}

/// Her agent's first user text of the one wake a test ran.
fn agent_first_input(rig: &Rig) -> String {
    match rig.agent.seen.borrow().first().and_then(|input| input.first()) {
        Some(InputItem::UserText { text }) => text.clone(),
        other => panic!("the agent's first item is her input: {other:?}"),
    }
}

/// `line` as the first user text renders it: the room, sender, event and quoted text, one line.
fn rendered_len(seq: u64, text_len: usize) -> usize {
    format!(r#"room="{}" sender="{META}" event="$e{seq}" text=""#, room(1)).len() + text_len + 1
}

/// A day's backlog wakes her with the newest lines up to the byte budget. Lines of different lengths, so a budget counted from the oldest
/// line, or a count read off what is shown, comes out otherwise: the lines shown are exactly the newest ones the budget holds, the count
/// of the others and where the oldest of them was are said, and what the note says is true, the others are acked with the wake.
#[test]
fn t_h4_a_backlog_over_the_budget_shows_the_newest_lines_and_says_how_many_it_left_out() {
    let text_len = |n: u64| 100 + usize::try_from(n % 7).unwrap() * 45;
    let lines: Vec<ChatDelivery> = (1..=300).map(|n| line(n, &room(1), META, &format!("{n:04} {}", "x".repeat(text_len(n) - 5)))).collect();
    let rig = Rig::new(lines);
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "I am here."));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(300) }, "every line is acked, shown or not");
    let input = agent_first_input(&rig);
    // The count by hand: newest first, each line and its newline, until the next would pass the budget.
    let (mut used, mut kept) = (0, 0_u64);
    while kept < 300 && used + rendered_len(300 - kept, text_len(300 - kept)) < HELD_LINES_BUDGET {
        used += rendered_len(300 - kept, text_len(300 - kept)) + 1;
        kept += 1;
    }
    let dropped = 300 - kept;
    assert!(dropped > 20 && kept > 20, "the budget cut the lines: {kept} kept");
    assert_eq!(input.matches("event=").count() as u64, kept);
    for n in 1..=300_u64 {
        assert_eq!(input.contains(&format!("event=\"$e{n}\"")), n > dropped, "line {n}: the newest {kept} are shown and no other");
    }
    assert!(input.contains(&format!("\n{dropped} older line(s) were not shown, the oldest in room=\"{}\" at {}.", room(1), DateTime::from_timestamp_millis(i64::try_from(BASE_MS - 120_000 + 1000).unwrap()).unwrap().to_rfc3339())), "the count, and the room and time of the oldest of those left out (line 1): {}", &input[..700.min(input.len())]);
    assert!(input.contains("are not in this input") && input.contains("will be marked handled when this wake completes") && !input.contains("read tool"), "the note says what became of them, and points at no tool");
    assert!(input.len() < HELD_LINES_BUDGET + 8 * 1024, "the input is bounded: {}", input.len());
}

/// A single newest line over the whole budget is kept, with the older line left out: the wake is never given nothing to answer.
#[test]
fn t_h5_a_newest_line_over_the_budget_is_kept_and_the_older_one_is_left_out() {
    let rig = Rig::new(vec![line(1, &room(1), META, "older and small"), line(2, &room(1), META, &format!("big {}", "y".repeat(HELD_LINES_BUDGET + 100)))]);
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "I am here."));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(2) });
    let input = agent_first_input(&rig);
    assert!(input.contains("big yyy") && !input.contains("older and small"), "the newest is kept alone");
    assert!(input.contains("\n1 older line(s) were not shown, the oldest in room=\"!dm-1:gamecult.org\" at "), "{}", &input[..400.min(input.len())]);
    assert_eq!(input.matches("event=").count(), 1);
}

/// What her agent did in this wake reaches this wake's Interpreter: its shell command stands in the prompt's ACTS section, and a
/// wake whose agent made no call says so.
#[test]
fn t_a2_the_interpreter_reads_this_wakes_shell_command() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    let call = ToolCall { call_id: "sh".into(), name: "shell".into(), arguments: json!({ "command": "ls /srv/commons" }).to_string() };
    rig.agent.answers.borrow_mut().push_back(Ok(Stepped { items: vec![InputItem::ToolCall { call_id: call.call_id.clone(), name: call.name.clone(), arguments: call.arguments.clone() }], text: String::new(), calls: vec![call], stop: StopReason::ToolUse, usage: spent() }));
    let model = Tally::default();
    rig.run(model.clone());
    let interpreted = model.0.borrow().iter().filter(|prompt| prompt.starts_with(INTERPRETER)).cloned().collect::<Vec<_>>();
    assert!(!interpreted.is_empty());
    for prompt in &interpreted {
        let acts = prompt.split("\nACTS\n").nth(1).unwrap_or_else(|| panic!("no ACTS section: {prompt}")).split("NARRATION").next().unwrap();
        assert!(acts.contains("shell") && acts.contains("\"ls /srv/commons\""), "{acts}");
    }

    let quiet = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    let model = Tally::default();
    quiet.run(model.clone());
    assert!(model.0.borrow().iter().filter(|prompt| prompt.starts_with(INTERPRETER)).all(|prompt| prompt.contains("\nACTS\nHer agent made no tool call.\n")), "an earlier wake's commands do not leak into this one");
}

/// W1: a one-turn wake writes one turn row, which holds the lines and names the turn; the wake record is no longer the row that holds them. Every
/// call of her agent is named for the turn, so a second turn of the wake cannot repeat a request id.
#[test]
fn t_w1_a_one_turn_wake_writes_one_turn_row() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "Morning. I am here."));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) });
    let turns = rig.turns();
    assert_eq!(turns.len(), 1);
    let turn = &turns[0];
    assert!(!is_wake(turn));
    assert_eq!((turn["turn"].clone(), turn["status"].as_str(), turn["held"].clone(), turn["model_calls"].clone(), turn["tool_calls"].clone()), (json!(1), Some("completed"), json!(["$e1"]), json!(2), json!(1)));
    let wake = turn["wake"].as_str().unwrap();
    assert!(wake.starts_with("n0-"), "{wake}");
    let records = rig.records();
    assert_eq!((records.len(), records[0]["held"].clone(), records[0].get("acted")), (1, json!([]), None), "the wake record holds no line a turn held");
    let calls: Vec<String> = rig.all_records().iter().filter(|row| row["agent"] == "call").map(|row| row["call"].as_str().unwrap().to_owned()).collect();
    assert_eq!(calls, [format!("{wake}-t1-m1"), format!("{wake}-t1-m2")], "a request id names the wake, the turn and the call");
    assert!(rig.all_records().iter().filter(|row| matches!(row["agent"].as_str(), Some("call" | "settle" | "receipt"))).all(|row| row["wake"] == format!("{wake}-t1")), "her agent's calls and receipts say which turn they belong to");
}

/// W1-I2 and the kill: a start that dies after its agent's turn and before its wake record has decided the lines it answered, and
/// acked them, and its next wake is told what the turn did.
#[test]
fn t_w1_a_start_killed_after_its_turn_has_decided_and_acked_its_lines_and_is_told_next_wake() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    rig.mouth.refuses.set(Some(Refusal::RoomMoved));
    rig.agent.answers.borrow_mut().push_back(says(&room(1), "QUIETLINE"));
    // The wake record is the last thing a start writes: one that cannot be written is a start that died before it.
    *rig.trace.fail_suffix.borrow_mut() = "-w".into();
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) }, "the turn row decided the line, and the ack followed it");
    assert!(rig.records().is_empty(), "no wake record exists");
    assert_eq!(rig.turns().len(), 1);
    *rig.trace.fail_suffix.borrow_mut() = String::new();
    rig.mouth.refuses.set(None);
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "still there?"));
    let second = Tally::default();
    rig.run(second.clone());
    let seen = rig.agent.seen.borrow();
    let Some(InputItem::UserText { text: input }) = seen.last().and_then(|items| items.last()) else { panic!("her agent was given a user text") };
    assert!(input.contains("still there?") && !input.contains("morning, are you there"), "the first line was not answered again: {input}");
    drop(seen);
    let persona = second.0.borrow().iter().find(|prompt| !prompt.starts_with("You are a private Projector.") && !prompt.starts_with(INTERPRETER)).cloned().unwrap();
    assert!(persona.contains("QUIETLINE") && persona.contains("did not go out"), "the turn's receipt is told at her next wake: {persona}");
}

/// W1-I1: without the ack, the row alone keeps a start that answered a line from waking for it again.
#[test]
fn t_w1_the_turn_row_alone_keeps_an_answered_line_from_waking_her_again() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    *rig.trace.fail_suffix.borrow_mut() = "-w".into();
    rig.mouth.ack_fails.set(true);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: None }, "neither the wake record nor the ack landed");
    *rig.trace.fail_suffix.borrow_mut() = String::new();
    rig.mouth.ack_fails.set(false);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 0, turns: 0, ended: None, acked_through: Some(1) }, "the turn row decided the line: no second wake, only the ack");
    assert_eq!(rig.agent.seen.borrow().len(), 1);
}

/// W1-I2: a turn row that cannot be written decides nothing, so no ack follows the turn. The wake ends there (nothing of the turn is decided, so no
/// later line is taken on a guess), and the wake record, which holds the lines no turn row did, is what decides them; the ack follows it.
#[test]
fn t_w1_a_turn_row_that_cannot_be_written_is_decided_by_the_wake_record_and_acked_behind_it() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning, are you there")]);
    *rig.trace.fail_suffix.borrow_mut() = "-t1".into();
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Failed), acked_through: Some(1) });
    assert!(rig.turns().is_empty());
    assert_eq!(rig.records()[0]["held"], json!(["$e1"]), "the wake record holds the lines no turn row did");
    assert_eq!(rig.log.all().iter().filter(|what| *what == "ack").count(), 1, "one ack, and it follows the wake record: {:?}", rig.log.all());
    assert!(rig.log.all().iter().position(|what| what == "ack") > rig.log.all().iter().position(|what| what == "row:wake"));
}

mod open_wake;
