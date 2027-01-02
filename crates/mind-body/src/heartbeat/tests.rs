//! Behaviour of the shared heartbeat through its ports: a fake brake, fake
//! mouths, real minds over temporary directories, a recording launcher and a
//! fixed clock. Every rule is pinned by a test that fails when the rule breaks.
//!
//! The rig's beat is 900 s. When a Mind last took a turn is the heartbeat's own
//! state (`HeartbeatState::last_turn_at`), so a test sets it; whether she is in a
//! turn is her unit, which the recording launcher answers.

use std::cell::{Cell, RefCell};

use chrono::Duration;
use cultnet_rs::Selection;
use eureka_pipeline::{PipelineDocument, PipelineKind as K};
use huginn_mind::PipelineSelectionPage;
use tempfile::TempDir;

use super::*;
use crate::persona::Trace;
use crate::address::addresses;
use crate::control::{Brake, ControlState, SwarmState};
use crate::testkit::{Fixed, Recording, TestMind, at, reference};

/// The rig's beat, in seconds.
const BEAT_S: u32 = 900;

struct Counting<'a> {
    inner: &'a TestMind,
    calls: &'a Cell<u32>,
    /// Every admission asked of her mind: the heartbeat asks none.
    admits: &'a Cell<u32>,
    /// Reads of the stewardship kind, and whether they fail while everything else answers.
    stewardship_reads: &'a Cell<u32>,
    stewardship_down: &'a Cell<bool>,
}

impl MindPort for Counting<'_> {
    fn instance(&self) -> &Slug {
        self.inner.instance()
    }

    fn query(&self, selection: &Selection) -> Result<PipelineSelectionPage> {
        self.calls.set(self.calls.get() + 1);
        if selection.schemas.iter().flatten().any(|schema| schema == K::Stewardship.type_id()) {
            self.stewardship_reads.set(self.stewardship_reads.get() + 1);
            if self.stewardship_down.get() {
                return Err(anyhow!("the stewardship read failed"));
            }
        }
        self.inner.query(selection)
    }

    fn admit(&self, agent: &str, session: &str, documents: Vec<PipelineDocument>) -> Result<huginn_mind::PipelineAdmissionOutcome> {
        self.calls.set(self.calls.get() + 1);
        self.admits.set(self.admits.get() + 1);
        self.inner.admit(agent, session, documents)
    }
}

struct FakeControl {
    swarm: RefCell<SwarmState>,
    braked: RefCell<Vec<String>>,
}

impl FakeControl {
    fn new() -> Self {
        let brake = Brake { released: true, set_at: at(0), set_by: "op".into() };
        Self { swarm: RefCell::new(SwarmState { brake: Some(brake) }), braked: RefCell::default() }
    }
}

impl Control for FakeControl {
    fn envelope(&self) -> SwarmEffective {
        self.swarm.borrow().effective()
    }

    fn effective(&self, instance: &Slug) -> Effective {
        let brake = Brake { released: !self.braked.borrow().contains(&instance.0), set_at: at(0), set_by: "op".into() };
        ControlState { brake: Some(brake) }.effective(instance, self.envelope())
    }
}

#[derive(Default)]
struct FakeChat {
    deliveries: RefCell<Vec<ChatDelivery>>,
    pending_calls: Cell<u32>,
}

impl Chat for FakeChat {
    fn pending(&self, after_seq: u64) -> Result<crate::chat_client::ChatPending> {
        self.pending_calls.set(self.pending_calls.get() + 1);
        Ok(crate::chat_client::ChatPending { persona: "eureka".into(), deliveries: self.deliveries.borrow().iter().filter(|delivery| delivery.seq > after_seq).cloned().collect(), tail: None, tail_gaps: vec![] })
    }

    fn send(&self, _: &crate::chat_client::ChatSendRequest) -> Result<crate::chat_client::ChatSendReceipt> {
        panic!("the heartbeat sends nothing")
    }

    fn open_direct(&self, _: &crate::chat_client::ChatOpenDirectRequest) -> Result<crate::chat_client::ChatOpenDirectReceipt> {
        panic!("the heartbeat opens nothing")
    }

    fn fetch(&self, _: &crate::chat_client::ChatFetchRequest) -> Result<crate::chat_client::ChatFetchReceipt> {
        panic!("the heartbeat fetches nothing")
    }

    fn redact(&self, _: &crate::chat_client::ChatRedactRequest) -> Result<crate::chat_client::ChatRedactReceipt> {
        panic!("the heartbeat redacts nothing")
    }

    fn kick(&self, _: &crate::chat_client::ChatKickRequest) -> Result<crate::chat_client::ChatKickReceipt> {
        panic!("the heartbeat kicks nothing")
    }

    fn ack(&self, _: u64) -> Result<()> {
        panic!("the heartbeat never acks a delivery")
    }

    fn read(&self, _: &crate::chat_client::ChatRead) -> Result<()> {
        panic!("the heartbeat reads nothing")
    }
}

#[derive(Default)]
struct MemStore {
    state: RefCell<Option<HeartbeatState>>,
    traces: RefCell<Vec<PollTrace>>,
    addressing: RefCell<Option<Addressing>>,
    addressing_saves: Cell<u32>,
    /// `save` into the order a launcher's `start` logs into.
    log: std::rc::Rc<RefCell<Vec<&'static str>>>,
}

impl Store for MemStore {
    fn load(&self) -> Result<Option<HeartbeatState>> {
        Ok(self.state.borrow().clone())
    }

    fn save(&self, state: &HeartbeatState) -> Result<()> {
        self.log.borrow_mut().push("save");
        *self.state.borrow_mut() = Some(state.clone());
        Ok(())
    }

    fn record(&self, trace: &PollTrace) -> Result<()> {
        self.traces.borrow_mut().push(trace.clone());
        Ok(())
    }

    fn load_addressing(&self) -> Result<Option<Addressing>> {
        Ok(self.addressing.borrow().clone())
    }

    fn save_addressing(&self, addressing: &Addressing) -> Result<()> {
        self.addressing_saves.set(self.addressing_saves.get() + 1);
        *self.addressing.borrow_mut() = Some(addressing.clone());
        Ok(())
    }
}

fn persona(slug: &str, name: &str) -> PersonaId {
    PersonaId { slug: Slug(slug.into()), public_name: name.into(), handle: slug.into(), matrix_id: format!("@{slug}:chat"), huginn: "127.0.0.1:4100".parse().unwrap() }
}

fn delivery(seq: u64, sender: &str, text: &str, mentions: &[&str]) -> ChatDelivery {
    ChatDelivery {
        seq,
        room_alias: "#swarm:chat".into(),
        room_id: "!swarm:chat".into(),
        event_id: format!("$e{seq}"),
        sender: sender.into(),
        sender_display: sender.into(),
        text: text.into(),
        at_unix_ms: 1,
        context: vec![],
        mentions: mentions.iter().map(|id| (*id).to_string()).collect(),
        is_direct: false,
        image: None,
        basis: None,
        form: crate::chat_client::Form::Message,
        reply_to: crate::chat_client::ReplyLink::Absent,
    }
}

/// A line in a room where a Mind spoke just before it: the floor is not open to anyone.
fn quiet(line: ChatDelivery) -> ChatDelivery {
    ChatDelivery { context: vec![crate::chat_client::ContextLine { sender: "@ann:chat".into(), text: "x".into(), at_unix_ms: 0 }], ..line }
}

const ANN: usize = 0;
const BOB: usize = 1;
const NAMES: [&str; 2] = ["ann", "bob"];

/// A Persona's trace as the poll reads it: the records her drain wrote, or none readable.
#[derive(Default)]
struct FakeTrace {
    rows: RefCell<Vec<serde_json::Value>>,
    unreadable: Cell<bool>,
}

impl Trace for FakeTrace {
    fn record(&self, _: &str, record: &serde_json::Value) -> Result<()> {
        self.rows.borrow_mut().push(record.clone());
        Ok(())
    }
}

impl TraceView for FakeTrace {
    fn records(&self) -> Result<Vec<serde_json::Value>> {
        if self.unreadable.get() {
            bail!("her trace is unreadable");
        }
        Ok(self.rows.borrow().clone())
    }
}

struct Rig {
    traces: Vec<FakeTrace>,
    minds: Vec<TestMind>,
    calls: Vec<Cell<u32>>,
    admits: Cell<u32>,
    stewardship_reads: Cell<u32>,
    stewardship_down: Cell<bool>,
    chats: Vec<FakeChat>,
    control: FakeControl,
    launcher: Recording,
    clock: Fixed,
    store: MemStore,
    config: Config,
}

impl Rig {
    fn new() -> Box<Self> {
        Box::new(Self {
            traces: vec![FakeTrace::default(), FakeTrace::default()],
            minds: vec![TestMind::seeded_as("ann"), TestMind::seeded_as("bob")],
            calls: vec![Cell::new(0), Cell::new(0)],
            admits: Cell::new(0),
            stewardship_reads: Cell::new(0),
            stewardship_down: Cell::new(false),
            chats: vec![FakeChat::default(), FakeChat::default()],
            control: FakeControl::new(),
            launcher: Recording::default(),
            clock: Fixed(Cell::new(at(1_000_000))),
            store: MemStore::default(),
            config: Config::new(vec![persona("ann", "Ann"), persona("bob", "Bob")], vec!["@op:chat".into()], BEAT_S).unwrap(),
        })
    }

    fn now(&self) -> DateTime<Utc> {
        self.clock.0.get()
    }

    fn advance(&self, seconds: i64) {
        self.clock.0.set(self.now() + Duration::seconds(seconds));
    }

    fn say(&self, who: usize, delivery: ChatDelivery) {
        self.chats[who].deliveries.borrow_mut().push(delivery);
    }

    fn poll(&self) -> Outcome {
        let ports: Vec<Counting> = self
            .minds
            .iter()
            .zip(&self.calls)
            .map(|(inner, calls)| Counting { inner, calls, admits: &self.admits, stewardship_reads: &self.stewardship_reads, stewardship_down: &self.stewardship_down })
            .collect();
        let seats: Vec<Seat> = self.config.personas.iter().enumerate().map(|(index, who)| Seat { who: who.clone(), mind: &ports[index], chat: &self.chats[index], trace: &self.traces[index] }).collect();
        let organs = Organs { seats: &seats, control: &self.control, launcher: &self.launcher, clock: &self.clock, store: &self.store };
        poll(&organs, &self.config).unwrap()
    }

    /// The stored state, made if there is none, changed by `change`.
    fn with_state(&self, change: impl FnOnce(&mut HeartbeatState)) {
        let mut state = self.store.state.borrow().clone().unwrap_or(HeartbeatState { last_beat_at: DateTime::<Utc>::UNIX_EPOCH, handled_mentions: vec![], last_turn_at: BTreeMap::new(), retired_slot_3: BTreeMap::new() });
        change(&mut state);
        *self.store.state.borrow_mut() = Some(state);
    }

    /// The heartbeat last woke `who` for a turn `ago` seconds before now.
    fn turn(&self, who: usize, ago: i64) {
        let at = self.now() - Duration::seconds(ago);
        self.with_state(|state| {
            state.last_turn_at.insert(NAMES[who].into(), at);
        });
    }

    /// The beat fell now, so only an off-beat wake can start a unit.
    fn beat_fell(&self) {
        let now = self.now();
        self.with_state(|state| state.last_beat_at = now);
    }

    fn launched(&self) -> Vec<Slug> {
        self.launcher.started.borrow().iter().map(|(slug, _)| slug.clone()).collect()
    }

    fn started_turns(&self) -> Vec<(String, RunTurn)> {
        self.launcher.started.borrow().iter().map(|(slug, turn)| (slug.0.clone(), *turn)).collect()
    }

    /// Her unit ends, as her turn would.
    fn end_unit(&self, who: usize) {
        self.launcher.kill_as(&Slug(NAMES[who].into()), RunTurn::PersonaTurn);
    }

    /// Her turn finished: her unit ends, her trace holds the pending lines decided and her drain acked them, so her chat holds none of it.
    fn finish_turn(&self, who: usize) {
        self.end_unit(who);
        let held: Vec<String> = self.chats[who].deliveries.borrow().iter().map(|line| line.event_id.clone()).collect();
        self.traces[who].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": held, "at": self.now().to_rfc3339() }));
        self.chats[who].deliveries.borrow_mut().clear();
    }

    /// Her turn failed: her unit ends, her trace holds a failed record, and her chat still holds the lines.
    fn fail_turn(&self, who: usize) {
        self.end_unit(who);
        self.traces[who].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": [], "failed": "the connector did not answer: unavailable", "outage": true, "at": self.now().to_rfc3339() }));
    }

    /// Her unit is active.
    fn in_a_turn(&self, who: usize) {
        self.launcher.revive_as(&Slug(NAMES[who].into()), RunTurn::PersonaTurn);
    }

    fn total_calls(&self) -> u32 {
        self.calls.iter().map(Cell::get).sum::<u32>() + self.chats.iter().map(|chat| chat.pending_calls.get()).sum::<u32>()
    }

    fn notes(&self) -> Vec<String> {
        self.store.traces.borrow().iter().flat_map(|trace| trace.instances.iter().map(|instance| instance.note.clone())).collect()
    }
}

/// A rig on the beat's far side, so only an off-beat wake can start a unit.
fn quiet_rig() -> Box<Rig> {
    let rig = Rig::new();
    rig.turn(ANN, 10);
    rig.turn(BOB, 10);
    rig.beat_fell();
    rig
}

#[test]
fn each_persona_carries_her_own_huginn_and_a_missing_or_malformed_one_refuses_the_config() {
    let specs = "ann,ann,Ann,@ann:chat,rudp://127.0.0.1:4101; bob,bob,Bob Smith,@bob:chat,rudp://10.0.0.2:4102";
    let personas: Vec<PersonaId> = specs.split(';').map(PersonaId::parse).collect::<Result<_>>().unwrap();
    assert_eq!(personas.iter().map(|who| who.huginn.to_string()).collect::<Vec<_>>(), ["127.0.0.1:4101", "10.0.0.2:4102"]);
    for bad in ["ann,ann,Ann,@ann:chat", "ann,ann,Ann,@ann:chat,", "ann,ann,Ann,@ann:chat,127.0.0.1:4101", "ann,ann,Ann,@ann:chat,rudp://localhost:4101"] {
        assert!(PersonaId::parse(bad).is_err(), "{bad}");
    }
    assert!(Config::new(personas.clone(), vec![], 0).is_err(), "a beat of zero seconds is refused");
    let refused = Config::new(personas, vec!["@bob:chat".into()], 60).map(|_| ()).unwrap_err();
    assert!(format!("{refused:#}").contains("operator id is also a persona"), "a sender is the operator or a Mind, never both");
}

#[test]
fn a_held_swarm_brake_reads_nothing() {
    let rig = Rig::new();
    rig.control.swarm.borrow_mut().brake.as_mut().unwrap().released = false;
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    assert_eq!(rig.poll(), Outcome::Held(HeldReason::BrakeHeld));
    assert_eq!(rig.total_calls(), 0, "no mind and no mouth was touched");
    assert!(rig.store.state.borrow().is_none() && rig.launched().is_empty());
}

#[test]
fn a_beat_wakes_exactly_one_persona_the_one_who_has_waited_longest() {
    let rig = Rig::new();
    rig.turn(ANN, 3000);
    rig.turn(BOB, 1000);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "both are idle and the beat is due, but one beat is one turn");
    assert_eq!(rig.started_turns(), vec![("ann".to_string(), RunTurn::PersonaTurn)]);
    let state = rig.store.state.borrow().clone().unwrap();
    assert_eq!(state.last_turn_at.get("ann"), Some(&rig.now()), "the wake is her last turn");
    let trace = rig.store.traces.borrow().last().cloned().unwrap();
    assert_eq!((trace.tempo_s, trace.launches.clone()), (BEAT_S, vec!["ann".to_string()]));
    assert!(trace.instances[ANN].busy);
}

#[test]
fn the_next_beat_falls_a_beat_later_and_waiting_alone_round_robins() {
    let rig = Rig::new();
    rig.turn(ANN, 3000);
    rig.turn(BOB, 1000);
    rig.poll();
    rig.end_unit(ANN);
    rig.advance(60);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "the beat of 900 s has not passed");
    rig.advance(900);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "bob has now waited longest");
    assert_eq!(rig.store.state.borrow().as_ref().unwrap().last_beat_at, rig.now());
}

#[test]
fn the_beat_is_the_configured_one() {
    let mut rig = Rig::new();
    rig.config.beat_s = 3600;
    rig.turn(ANN, 10);
    rig.turn(BOB, 10);
    rig.beat_fell();
    rig.advance(3599);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] });
    rig.advance(1);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    assert_eq!(rig.store.traces.borrow().last().unwrap().tempo_s, 3600);
}

#[test]
fn a_mind_whose_start_keeps_failing_neither_starves_the_beat_nor_reads_as_never_acted() {
    let rig = Rig::new();
    rig.turn(ANN, 5000);
    rig.turn(BOB, 1000);
    *rig.launcher.fail_for.borrow_mut() = Some(Slug("ann".into()));
    for beat in 1..=12 {
        rig.advance(1000);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "beat {beat}");
        rig.end_unit(BOB);
        let trace = rig.store.traces.borrow().last().cloned().unwrap();
        assert!(trace.instances[ANN].note.contains("start failed"), "beat {beat}: {:?}", trace.instances[ANN]);
        assert!(trace.instances[ANN].idle_s >= 5000, "beat {beat}: a failed start is no turn: {:?}", trace.instances[ANN]);
    }
    assert_eq!(rig.launched().iter().filter(|slug| slug.0 == "bob").count(), 12);
}

#[test]
fn the_longest_waiter_wins() {
    let rig = Rig::new();
    rig.turn(ANN, 1500);
    rig.turn(BOB, 1000);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
}

#[test]
fn the_operator_naming_a_persona_wakes_her_at_once_off_the_beat_and_once_per_message() {
    let rig = quiet_rig();
    rig.say(BOB, delivery(1, "@op:chat", "Bob, a word", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "the beat has just fallen, and the operator does not wait for the next");
    assert_eq!(rig.store.state.borrow().as_ref().unwrap().last_beat_at, rig.now(), "an off-beat wake does not move the beat");
    // Her turn ends without acking; the same message does not wake her again.
    rig.finish_turn(BOB);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] });
    assert_eq!(rig.launched(), vec![Slug("bob".into())]);
    // A tag in m.mentions counts as naming.
    rig.say(ANN, delivery(2, "@op:chat", "please look", &["@ann:chat"]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
}

#[test]
fn another_mind_tagging_a_persona_wakes_her_once_off_the_beat_and_a_name_in_prose_does_not() {
    let rig = quiet_rig();
    rig.say(BOB, delivery(1, "@ann:chat", "Bob, a word", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a name in a Mind's prose wakes no one");
    rig.say(BOB, delivery(2, "@ann:chat", "a word", &["@bob:chat"]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a Mind of the roster tagging her wakes her at once");
    rig.finish_turn(BOB);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "the same message polled again wakes nobody");
}

#[test]
fn a_mind_naming_no_one_or_herself_wakes_nobody() {
    let rig = quiet_rig();
    rig.say(BOB, delivery(1, "@ann:chat", "nothing to anyone", &[]));
    rig.say(BOB, delivery(2, "@bob:chat", "Bob reminds Bob", &["@bob:chat"]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] });
}

#[test]
fn a_member_naming_a_persona_wakes_her_at_once() {
    let rig = Rig::new();
    rig.turn(ANN, 1000);
    rig.turn(BOB, 90);
    rig.beat_fell();
    rig.say(BOB, delivery(1, "@member:chat", "Bob, are you there?", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a member addressing her wakes her off the beat");
    assert_eq!(rig.store.traces.borrow().last().unwrap().instances[BOB].urgency_permille, 1000);
}

#[test]
fn a_member_message_naming_nobody_of_hers_scores_nobody() {
    let rig = Rig::new();
    rig.turn(ANN, 1000);
    rig.turn(BOB, 90);
    rig.beat_fell();
    rig.say(BOB, quiet(delivery(1, "@member:chat", "good morning, swarm", &[])));
    rig.say(BOB, quiet(delivery(2, "@member:chat", "is BDS green?", &[])));
    rig.advance(900);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "BDS is nobody's here: no one stewards it");
}

/// `who` also stewards `repo`, with `names` listed or none.
fn steward(rig: &Rig, who: usize, repo: &str, names: &[&str]) {
    rig.minds[who].committed(vec![PipelineDocument::Stewardship(eureka_pipeline::PipelineStewardship {
        instance: Slug(NAMES[who].into()),
        repo: repo.into(),
        sequence: 1,
        assigned_on: eureka_pipeline::Date("2026-11-06".into()),
        note: "assigned".into(),
        names: names.iter().map(|name| (*name).into()).collect(),
    })]);
}

#[test]
fn the_operator_naming_a_project_untagged_wakes_its_idle_steward_once_off_the_beat() {
    let rig = quiet_rig();
    steward(&rig, ANN, "GameCult/BadDaySimulator", &["BDS"]);
    rig.say(ANN, delivery(1, "@op:chat", "BDS is down", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    rig.finish_turn(ANN);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "the same message polled again wakes nobody");
    rig.say(ANN, delivery(2, "@op:chat", "BDSX is down", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a substring of a name is not the name");
}

#[test]
fn a_listed_name_wakes_on_its_exact_spelling_only_and_a_derived_name_in_any_case() {
    let rig = quiet_rig();
    steward(&rig, ANN, "GameCult/Thing", &["Thing"]);
    rig.say(ANN, delivery(1, "@op:chat", "one more thing", &[]));
    rig.say(ANN, delivery(2, "@op:chat", "THING", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a listed name is exactly as written");
    rig.say(ANN, delivery(3, "@op:chat", "Thing is broken", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    let rig = quiet_rig();
    steward(&rig, BOB, "GameCult/BadDaySimulator", &[]);
    rig.say(BOB, delivery(1, "@op:chat", "is the BAD DAY SIMULATOR build green?", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a derived name matches in any case");
}

#[test]
fn a_member_naming_a_project_wakes_its_steward_and_a_mind_naming_it_in_prose_does_not() {
    let rig = quiet_rig();
    steward(&rig, BOB, "GameCult/BadDaySimulator", &["BDS"]);
    rig.say(BOB, delivery(1, "@ann:chat", "BDS needs a look", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a Mind's prose naming her project wakes no one");
    let rig = Rig::new();
    rig.turn(ANN, 1000);
    rig.turn(BOB, 90);
    steward(&rig, BOB, "GameCult/BadDaySimulator", &["BDS"]);
    rig.beat_fell();
    rig.say(BOB, delivery(1, "@member:chat", "is BDS green?", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a member naming her project wakes her");
}

#[test]
fn a_stewardship_is_read_only_when_chat_is_pending_and_a_failed_read_keeps_her_roster_names() {
    let rig = quiet_rig();
    rig.poll();
    assert_eq!(rig.stewardship_reads.get(), 0, "nothing pending, nothing read");
    rig.stewardship_down.set(true);
    rig.say(ANN, delivery(1, "@op:chat", "Ann, a word", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "her own name still wakes her");
    assert_eq!(rig.stewardship_reads.get(), 1, "one read for her one poll");
    assert!(rig.notes().iter().any(|note| note.contains("stewardship names unread")), "{:?}", rig.notes());
}

fn table_row(rig: &Rig, id: &str) -> Addressee {
    rig.store.addressing.borrow().as_ref().expect("the heartbeat wrote a table").minds.iter().find(|row| row.matrix_id() == id).cloned().expect("her row")
}

#[test]
fn the_heartbeat_writes_the_table_it_read_and_only_when_it_changed() {
    let rig = quiet_rig();
    steward(&rig, BOB, "GameCult/BadDaySimulator", &["BDS"]);
    rig.poll();
    assert_eq!(rig.store.addressing_saves.get(), 1, "the roster is written at the first poll");
    assert!(!addresses(&table_row(&rig, "@bob:chat"), &delivery(9, "@op:chat", "BDS is down", &[])), "nothing pending, nothing read: no project name yet");
    rig.say(BOB, quiet(delivery(1, "@member:chat", "hello", &[])));
    rig.poll();
    assert_eq!(rig.store.addressing_saves.get(), 2);
    assert!(addresses(&table_row(&rig, "@bob:chat"), &delivery(9, "@op:chat", "BDS is down", &[])));
    assert!(addresses(&table_row(&rig, "@ann:chat"), &delivery(9, "@op:chat", "Ann?", &[])) && !addresses(&table_row(&rig, "@ann:chat"), &delivery(9, "@op:chat", "BDS", &[])));
    rig.poll();
    assert_eq!(rig.store.addressing_saves.get(), 2, "an identical poll writes nothing");
}

#[test]
fn a_failed_stewardship_read_keeps_her_last_read_names_and_roster_names_when_none_are_stored() {
    let rig = quiet_rig();
    steward(&rig, BOB, "GameCult/BadDaySimulator", &["BDS"]);
    rig.say(BOB, quiet(delivery(1, "@member:chat", "hello", &[])));
    rig.poll();
    rig.stewardship_down.set(true);
    rig.say(BOB, delivery(2, "@op:chat", "BDS is down", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "her stored names still wake her");
    assert!(rig.notes().iter().any(|note| note.contains("stewardship names unread")), "{:?}", rig.notes());
    assert!(addresses(&table_row(&rig, "@bob:chat"), &delivery(9, "@op:chat", "BDS", &[])), "the table keeps her names");
    let rig = quiet_rig();
    steward(&rig, BOB, "GameCult/BadDaySimulator", &["BDS"]);
    rig.stewardship_down.set(true);
    rig.say(BOB, delivery(1, "@op:chat", "BDS is down", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "nothing stored: roster names only");
    rig.say(BOB, delivery(2, "@op:chat", "bob, a word", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] });
}

#[test]
fn an_operator_mention_wakes_no_busy_or_braked_persona() {
    let rig = quiet_rig();
    rig.control.braked.borrow_mut().push("ann".into());
    rig.say(ANN, delivery(1, "@op:chat", "Ann, now", &[]));
    rig.say(BOB, delivery(2, "@op:chat", "Bob, now", &[]));
    rig.in_a_turn(BOB);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] });
    assert_eq!(rig.launched(), vec![], "nothing started");
    rig.end_unit(BOB);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "the mention waits for her turn to end, and is answered once");
}

#[test]
fn a_braked_or_busy_persona_is_never_the_beat_winner() {
    let rig = Rig::new();
    rig.turn(ANN, 100_000);
    rig.turn(BOB, 100);
    rig.control.braked.borrow_mut().push("ann".into());
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "the longest waiter is braked");
    rig.end_unit(BOB);
    rig.control.braked.borrow_mut().clear();
    rig.in_a_turn(ANN);
    rig.advance(900);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "the longest waiter is in a turn");
}

#[test]
fn a_persona_that_has_never_acted_goes_first() {
    let rig = Rig::new();
    rig.turn(ANN, 100_000);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] });
}

// ---- C2 of the Persona-only map: the heartbeat writes no mind and starts no Self run ----

#[test]
fn a_mind_whose_self_holds_briefs_gets_a_persona_wake_and_no_self_run() {
    let rig = Rig::new();
    rig.turn(ANN, 3000);
    rig.turn(BOB, 1000);
    rig.minds[ANN].committed(vec![crate::testkit::run_in("ann", "old", RunTurn::PersonaTurn, eureka_pipeline::RunOperator::Mind, &[])]);
    let source = reference(K::Run, "ann:run:old");
    rig.minds[ANN].committed(vec![crate::testkit::close(source.clone(), crate::testkit::recorded())]);
    for label in ["first", "second"] {
        let PipelineDocument::FollowUp(mut brief) = crate::testkit::follow_up(label, &source) else { unreachable!() };
        brief.owner = "self-run".into();
        rig.minds[ANN].committed(vec![PipelineDocument::FollowUp(brief)]);
    }
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    assert_eq!(rig.started_turns(), vec![("ann".to_string(), RunTurn::PersonaTurn)], "her Persona's unit, never mind-self@");
}

#[test]
fn no_poll_admits_anything_to_any_mind_whatever_it_wakes() {
    let rig = Rig::new();
    let runs_before: Vec<usize> = rig.minds.iter().map(|mind| mind.ids(K::Run).len()).collect();
    rig.say(BOB, delivery(1, "@op:chat", "Bob, a word", &[]));
    // One poll wakes bob off the beat and ann on it; the next beat wakes one of them again.
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into()), Slug("ann".into())] });
    rig.end_unit(ANN);
    rig.end_unit(BOB);
    rig.advance(900);
    rig.poll();
    assert!(rig.launched().len() >= 3, "{:?}", rig.started_turns());
    assert_eq!(rig.admits.get(), 0, "no admission was asked of a mind");
    assert_eq!(rig.minds.iter().map(|mind| mind.ids(K::Run).len()).collect::<Vec<_>>(), runs_before, "no run was opened");
}

// ---- The store ----

/// A document of the dollar-initiative days, standing in for what an old `heartbeat.cc` holds.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.heartbeat.initiative.v1", schema = "OldInitiative")]
struct OldInitiative {
    #[cultcache(key = 0)]
    initiative: String,
}

fn trace_at(seconds: i64, tempo_s: u32) -> PollTrace {
    PollTrace { at: crate::testkit::at(seconds), tempo_s, instances: vec![], launches: vec!["ann".into()] }
}

fn state_at(milliseconds: i64) -> HeartbeatState {
    HeartbeatState { last_beat_at: crate::testkit::at(milliseconds), handled_mentions: vec!["ann:e1".into()], last_turn_at: BTreeMap::from([("ann".to_string(), crate::testkit::at(3))]), retired_slot_3: BTreeMap::new() }
}

#[test]
fn the_file_store_keeps_the_state_and_the_traces_and_reads_the_newest_trace() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("heartbeat.cc");
    let store = FileStore::new(&path);
    store.check().unwrap();
    assert_eq!((store.load().unwrap(), store.latest().unwrap()), (None, None), "no file is no state");
    let state = state_at(5);
    store.save(&state).unwrap();
    assert_eq!(store.load().unwrap(), Some(state));
    store.record(&trace_at(20, 600)).unwrap();
    store.record(&trace_at(10, 900)).unwrap();
    assert_eq!(store.latest().unwrap().map(|trace| trace.tempo_s), Some(600), "the newest by time, not by write order");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644, "Persona units read it");
    }
}

/// The state as the heartbeat before this cut wrote it: two slots.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.heartbeat.state.v1", schema = "HeartbeatState")]
struct StateBeforeTheCut {
    #[cultcache(key = 0)]
    last_beat_at: DateTime<Utc>,
    #[cultcache(key = 1)]
    handled_mentions: Vec<String>,
}

#[test]
fn a_state_written_before_the_cut_reads_with_no_turns() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("heartbeat.cc");
    let mut cache = CultCache::new();
    cache.register_entry_type::<StateBeforeTheCut>().unwrap();
    cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path)).unwrap();
    cache.pull_all_backing_stores().unwrap();
    cache.put(STATE_KEY, &StateBeforeTheCut { last_beat_at: crate::testkit::at(7), handled_mentions: vec!["ann:e1".into()] }).unwrap();
    let state = FileStore::new(&path).load().unwrap().expect("the old state reads");
    assert_eq!(state, HeartbeatState { last_beat_at: crate::testkit::at(7), handled_mentions: vec!["ann:e1".into()], last_turn_at: BTreeMap::new(), retired_slot_3: BTreeMap::new() });
}


/// The state as the e951555 build wrote it, and as deployed files still hold it: four slots, the last the owed waker's count.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.heartbeat.state.v1", schema = "HeartbeatState")]
struct StateWithOwedStarts {
    #[cultcache(key = 0)]
    last_beat_at: DateTime<Utc>,
    #[cultcache(key = 1)]
    handled_mentions: Vec<String>,
    #[cultcache(key = 2, default)]
    last_turn_at: BTreeMap<String, DateTime<Utc>>,
    #[cultcache(key = 3, default)]
    owed_starts: BTreeMap<String, u32>,
}

/// Soul s2 state-slot3-readonly: a deployed four-slot file loads, and the poll's save over it succeeds instead of refusing it read-only.
#[test]
fn a_four_slot_state_from_the_deployed_build_loads_and_saves() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("heartbeat.cc");
    let mut cache = CultCache::new();
    cache.register_entry_type::<StateWithOwedStarts>().unwrap();
    cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path)).unwrap();
    cache.pull_all_backing_stores().unwrap();
    cache.put(STATE_KEY, &StateWithOwedStarts { last_beat_at: crate::testkit::at(7), handled_mentions: vec!["ann:e1".into()], last_turn_at: BTreeMap::new(), owed_starts: BTreeMap::from([("ann".to_string(), 2)]) }).unwrap();
    drop(cache);
    let store = FileStore::new(&path);
    let mut state = store.load().unwrap().expect("the four-slot state reads");
    assert_eq!(state.handled_mentions, ["ann:e1"]);
    state.last_beat_at = crate::testkit::at(9);
    store.save(&state).expect("the save over a four-slot file is not refused");
    assert_eq!(store.load().unwrap().unwrap().last_beat_at, crate::testkit::at(9));
}
#[test]
fn an_old_heartbeat_store_fails_closed_naming_the_file_and_is_never_migrated() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("heartbeat.cc");
    let mut cache = CultCache::new();
    cache.register_entry_type::<OldInitiative>().unwrap();
    cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path)).unwrap();
    cache.pull_all_backing_stores().unwrap();
    cache.put("eureka", &OldInitiative { initiative: "3.5".into() }).unwrap();
    let store = FileStore::new(&path);
    for result in [store.check(), store.load().map(|_| ()), store.latest().map(|_| ()), store.save(&state_at(1)), store.record(&trace_at(1, 900))] {
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains(&path.display().to_string()) && error.contains("archive it, nothing migrates it"), "{error}");
    }
}

#[test]
fn the_file_store_reads_back_the_addressing_it_wrote_to_the_view() {
    let dir = TempDir::new().unwrap();
    let store = FileStore::new(dir.path().join("heartbeat.cc"));
    assert_eq!(store.addressing().unwrap(), None);
    let table = Addressing { minds: vec![Addressee::new("@bob:chat", ["Bob"]).with_stewardships([Name { text: "BDS".into(), exact: true }], [])] };
    store.save_addressing(&table).unwrap();
    assert_eq!(store.addressing().unwrap(), Some(table.clone()));
    assert_eq!(store.load_addressing().unwrap(), Some(table));
}

/// Matrix's word that a message is her DM, a tag or a reply wakes her off the beat from the operator; a notice or an edit never does,
/// whatever its basis, and a member's direct message wakes her too.
#[test]
fn matrixs_addressing_facts_wake_her_off_the_beat_only_on_a_message_from_the_roster() {
    use crate::chat_client::{Basis, Form};
    let with = |seq, sender: &str, basis, form| ChatDelivery { basis, form, ..delivery(seq, sender, "no name here", &[]) };
    for (basis, form, wakes) in [
        (Some(Basis::Direct), Form::Message, true),
        (Some(Basis::Tag), Form::Message, true),
        (Some(Basis::Reply), Form::Message, true),
        (Some(Basis::FollowUp), Form::Message, true),
        (Some(Basis::FollowUp), Form::Notice, false),
        (Some(Basis::Room), Form::Message, false),
        (None, Form::Message, false),
        (Some(Basis::Direct), Form::Notice, false),
        (Some(Basis::Tag), Form::Edit, false),
    ] {
        let rig = quiet_rig();
        rig.say(BOB, with(1, "@op:chat", basis, form));
        let launched = if wakes { vec![Slug("bob".into())] } else { vec![] };
        assert_eq!(rig.poll(), Outcome::Polled { launched }, "{basis:?} {form:?}");
    }
    let rig = quiet_rig();
    rig.say(BOB, with(1, "@stranger:chat", Some(Basis::Direct), Form::Message));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a member's direct message wakes her: no sender gate");
}

/// The fact the live poll lacked: a member's unaddressed line in a room named for a repo she stewards wakes her, and the same line
/// in a room named for nothing of hers does not.
#[test]
fn a_member_line_in_a_room_named_for_her_repo_wakes_her_off_the_beat() {
    let rig = quiet_rig();
    steward(&rig, BOB, "GameCult/Swarm", &["Zed"]);
    rig.say(BOB, quiet(ChatDelivery { room_alias: "#elsewhere:chat".into(), ..delivery(1, "@member:chat", "what a day", &[]) }));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a public room that is not hers wakes her only by address");
    rig.say(BOB, delivery(2, "@member:chat", "what a day", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "#swarm is named for her repo");
}

/// The wake rule over the facts the poll builds: the pending deliveries and their context, as Bob (`@bob:chat`) reads them.
mod wake_rule {
    use super::*;
    use crate::chat_client::ContextLine;

    const DAY: u64 = 86_400_000;
    const MINUTE: u64 = 60_000;

    fn bob() -> Addressee {
        Addressee::new("@bob:chat", ["Bob"])
    }

    fn minds() -> Vec<String> {
        vec!["@ann:chat".into(), "@bob:chat".into()]
    }

    fn said(sender: &str, at: u64) -> ContextLine {
        ContextLine { sender: sender.into(), text: "x".into(), at_unix_ms: at }
    }

    /// What the poll concludes for one delivery (its context is its own); `own` are her rooms.
    fn woken(line: &ChatDelivery, speaker: Speaker, own: &[&str]) -> Option<WakeCause> {
        let own: Vec<String> = own.iter().map(|room| (*room).to_owned()).collect();
        // The open floor is the caller's, narrowed to the pick (`floor_to`): these lines are judged without it.
        let facts = LineFacts { open_floor: false, ..pending_facts(&[line], "@bob:chat", &minds(), &own)[0] };
        wakes(&bob(), line, speaker, facts)
    }

    /// `MIND_RUN_BACKSTOP` alternating Mind lines, the last of them `ago` before `at`, a minute apart.
    fn backstop_minds(at: u64, ago: u64) -> Vec<ContextLine> {
        (0..MIND_RUN_BACKSTOP)
            .map(|index| {
                said(
                    if index % 2 == 0 { "@ann:chat" } else { "@bob:chat" },
                    at - ago - (MIND_RUN_BACKSTOP as u64 - index as u64) * MINUTE,
                )
            })
            .collect()
    }

    fn tag(room: &str, at: u64, context: Vec<ContextLine>) -> ChatDelivery {
        ChatDelivery { room_alias: room.into(), at_unix_ms: at, context, ..delivery(1, "@ann:chat", "a word", &["@bob:chat"]) }
    }

    #[test]
    fn a_minds_tag_wakes_her_after_a_silence_in_a_room_no_human_speaks_in() {
        let now = 2 * DAY;
        let old = backstop_minds(now, now - (MIND_RUN_BACKSTOP as u64 + 10) * MINUTE);
        assert_eq!(woken(&tag("#minds:chat", now, old.clone()), Speaker::Mind, &[]), Some(WakeCause::AddressedByMind), "Mind lines two days ago are no run now");
        let reply = ChatDelivery { basis: Some(Basis::Reply), is_direct: true, room_alias: "!dm:chat".into(), context: old, at_unix_ms: now, ..delivery(2, "@ann:chat", "a word", &[]) };
        assert_eq!(woken(&reply, Speaker::Mind, &[]), Some(WakeCause::AddressedByMind), "a Mind-to-Mind DM reply the same");
    }

    #[test]
    fn the_backstop_is_mind_run_backstop_lines_in_a_row_within_the_exchange_window() {
        let now = 3 * DAY;
        let under = backstop_minds(now, MINUTE)[1..].to_vec();
        assert_eq!(woken(&tag("#minds:chat", now, under), Speaker::Mind, &[]), Some(WakeCause::AddressedByMind), "one under the backstop still wakes");
        assert_eq!(woken(&tag("#minds:chat", now, backstop_minds(now, MINUTE)), Speaker::Mind, &[]), None, "MIND_RUN_BACKSTOP in a row wake no one");
        let after = |ago: u64| woken(&tag("#minds:chat", now, backstop_minds(now, ago)), Speaker::Mind, &[]);
        assert_eq!(after(29 * MINUTE), None, "the last of the run came exactly a window before: the run stands");
        assert_eq!(after(29 * MINUTE + 1), Some(WakeCause::AddressedByMind), "a moment longer and it is over");
    }

    #[test]
    fn a_minds_reply_or_tag_wakes_her_with_no_matrix_mention() {
        for basis in [Basis::Reply, Basis::Tag] {
            let line = ChatDelivery { basis: Some(basis), ..delivery(1, "@ann:chat", "a word", &[]) };
            assert_eq!(woken(&line, Speaker::Mind, &[]), Some(WakeCause::AddressedByMind), "{basis:?}");
        }
        assert_eq!(woken(&delivery(1, "@ann:chat", "a word", &[]), Speaker::Mind, &[]), None, "no mention, no basis");
    }

    #[test]
    fn only_a_new_message_wakes_her_on_every_path() {
        let own = ["#swarm:chat"];
        let exchange = ChatDelivery { room_alias: "#general:chat".into(), at_unix_ms: 10 * MINUTE, context: vec![said("@bob:chat", 5 * MINUTE)], ..delivery(3, "@member:chat", "fixed", &[]) };
        assert_eq!(woken(&exchange, Speaker::Member, &[]), Some(WakeCause::Human), "as a message, the line is in her exchange");
        assert_eq!(woken(&delivery(2, "@ci-bot:chat", "build green", &[]), Speaker::Member, &own), Some(WakeCause::Human), "and in her project room");
        for form in [Form::Edit, Form::Notice] {
            let formed = |line: ChatDelivery| ChatDelivery { form, ..line };
            assert_eq!(woken(&formed(ChatDelivery { is_direct: true, room_alias: "!dm:chat".into(), ..delivery(1, "@member:chat", "fixed", &[]) }), Speaker::Member, &[]), None, "{form:?} in a DM");
            assert_eq!(woken(&formed(delivery(2, "@ci-bot:chat", "build green", &[])), Speaker::Member, &own), None, "{form:?} in her project room");
            assert_eq!(woken(&formed(exchange.clone()), Speaker::Member, &[]), None, "{form:?} in her exchange");
            assert_eq!(woken(&formed(delivery(4, "@member:chat", "Bob?", &["@bob:chat"])), Speaker::Member, &[]), None, "{form:?} naming her");
            assert_eq!(woken(&formed(delivery(5, "@ann:chat", "a word", &["@bob:chat"])), Speaker::Mind, &[]), None, "{form:?} from a Mind carrying her mention");
        }
        let rig = quiet_rig();
        steward(&rig, BOB, "GameCult/Swarm", &[]);
        rig.say(BOB, ChatDelivery { form: Form::Notice, ..delivery(1, "@ci-bot:chat", "build green", &[]) });
        rig.say(BOB, ChatDelivery { form: Form::Edit, is_direct: true, room_alias: "!dm:chat".into(), ..delivery(2, "@member:chat", "fixed", &[]) });
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "off the beat, a notice and an edit start no turn");
    }

    #[test]
    fn a_direct_message_wakes_her_as_addressed_by_the_one_check_in_is_for() {
        let dm = ChatDelivery { is_direct: true, room_alias: "!dm:chat".into(), ..delivery(1, "@member:chat", "psst", &[]) };
        assert_eq!(woken(&dm, Speaker::Member, &[]), Some(WakeCause::AddressedByHuman));
    }

    pub(super) fn general(seq: u64, sender: &str, text: &str) -> ChatDelivery {
        ChatDelivery { room_alias: "#general:chat".into(), at_unix_ms: now_ms() + 1000 * seq, ..delivery(seq, sender, text, &[]) }
    }

    /// The rig's clock, in the unit the lines carry: a line said just now is within the exchange window of it.
    pub(super) fn now_ms() -> u64 {
        u64::try_from(at(1_000_000).timestamp_millis()).unwrap()
    }


    pub(super) fn said_in_general(rig: &Rig, line: ChatDelivery) {
        for who in [ANN, BOB] {
            rig.say(who, line.clone());
        }
    }

    #[test]
    fn a_member_naming_her_untagged_in_a_public_room_wakes_her() {
        assert_eq!(woken(&general(1, "@member:chat", "Bob, can you look at this?"), Speaker::Member, &[]), Some(WakeCause::AddressedByHuman));
    }

    #[test]
    fn a_newcomers_open_hello_wakes_exactly_one_mind_the_one_the_pick_names() {
        let rig = quiet_rig();
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "never-tied waits break to the lowest slug, as the beat's pick does");
        let rig = quiet_rig();
        rig.turn(ANN, 5);
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "the longer waiter takes it");
        rig.finish_turn(BOB);
        rig.advance(1);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "once per line: the Mind who took it is not woken again and no other is picked for it");
    }

    #[test]
    fn the_lines_a_wake_is_for_are_recorded_before_her_unit_starts_and_lapse_when_it_does_not_start() {
        let mut rig = quiet_rig();
        rig.launcher.log = rig.store.log.clone();
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        rig.store.log.borrow_mut().clear();
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
        let log = rig.store.log.borrow().clone();
        assert_eq!(log.iter().position(|step| *step == "start").and_then(|start| log[..start].iter().position(|step| *step == "save")), Some(0), "her state held the claim when her unit started: {log:?}");
        let state = rig.store.state.borrow().clone().unwrap();
        assert_eq!(woken_for(&state, "ann"), vec![state.handled_mentions[0].split_once(':').unwrap().1.to_owned()], "the line is hers");
        let rig = quiet_rig();
        rig.launcher.fail.set(true);
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] });
        rig.launcher.fail.set(false);
        rig.advance(1);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "nothing was taken: the claim of a start that did not happen lapsed, and the hello is judged afresh");
        let state = rig.store.state.borrow().clone().unwrap();
        assert!(woken_for(&state, "bob").is_empty() && woken_for(&state, "ann").len() == 1, "one claim, hers: {:?}", state.handled_mentions);
    }

    #[test]
    fn a_wake_is_for_the_line_that_woke_her_and_the_floor_lines_she_took_and_for_nothing_twice() {
        assert_eq!(claimed(Some("$a"), &["$b".into(), "$a".into()]), vec!["$a".to_owned(), "$b".to_owned()]);
        assert_eq!(claimed(None, &["$b".into()]), vec!["$b".to_owned()], "the beat's wake names no line of its own");
        assert!(claimed(None, &[]).is_empty());
    }

    #[test]
    fn a_second_hello_after_that_mind_answered_wakes_no_extra_mind() {
        let rig = quiet_rig();
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
        rig.finish_turn(ANN);
        rig.advance(60);
        let answered = vec![crate::chat_client::ContextLine { sender: "@ann:chat".into(), text: "welcome".into(), at_unix_ms: now_ms() + 1500 }];
        said_in_general(&rig, ChatDelivery { context: answered, ..general(2, "@other:chat", "me too, hello") });
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "she is in the exchange she opened; Bob is not picked for a line a Mind has answered the room on");
        let rig = quiet_rig();
        let answered = vec![crate::chat_client::ContextLine { sender: "@ann:chat".into(), text: "welcome".into(), at_unix_ms: now_ms() + 1500 }];
        rig.say(BOB, ChatDelivery { context: answered, ..general(2, "@other:chat", "me too, hello") });
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a Mind who was not in the exchange is not woken by it");
        let rig = quiet_rig();
        rig.say(BOB, ChatDelivery { context: vec![crate::chat_client::ContextLine { sender: "@ann:chat".into(), text: "welcome".into(), at_unix_ms: now_ms() + 1500 }], ..general(3, "@other:chat", "Bob, you too?") });
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "unless the line addresses her");
    }

    #[test]
    fn every_open_line_a_mind_took_in_one_wake_is_taken_and_a_line_tagging_anyone_is_not_open() {
        let rig = quiet_rig();
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        said_in_general(&rig, general(2, "@other:chat", "hello, I am new too"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
        rig.finish_turn(ANN);
        rig.advance(1);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "her one turn took both lines: Bob is not picked for the second");
        let rig = quiet_rig();
        said_in_general(&rig, ChatDelivery { mentions: vec!["@alice:chat".into()], ..general(3, "@newcomer:chat", "hello alice") });
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a line that tags a person is not the floor's");
    }

    #[test]
    fn a_start_that_fails_passes_the_hello_to_the_next_of_the_pick_in_the_same_poll() {
        let rig = quiet_rig();
        *rig.launcher.fail_for.borrow_mut() = Some(Slug("ann".into()));
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "Ann wins the pick, her unit will not start, and Bob takes the line in the same poll");
        assert!(rig.notes().iter().any(|note| note.contains("start failed")), "the refusal is still said");
        rig.finish_turn(BOB);
        for poll in 0..10 {
            rig.advance(1);
            assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "poll {poll}: Bob took it; Ann's broken unit is not tried for it again");
        }
    }

    #[test]
    fn when_every_start_fails_the_line_is_tried_once_per_mind_and_then_waits() {
        let rig = quiet_rig();
        rig.launcher.fail.set(true);
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] });
        rig.launcher.fail.set(false);
        rig.advance(1);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "nothing was taken, so the next poll picks again from the top");
    }

    #[test]
    fn the_beat_does_not_give_a_hello_one_mind_took_to_a_second_mind() {
        let rig = Rig::new();
        rig.turn(ANN, 5000);
        rig.turn(BOB, 4000);
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "the beat is due: Ann takes the floor and the beat does not wake Bob on the same line");
        rig.advance(1);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "nor a poll later, Ann still in her turn, while the line is within the exchange window");
        rig.advance(31 * 60);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a Mind that holds only an old taken line is woken by the beat like any other");
    }

    #[test]
    fn an_old_hello_whose_taken_key_was_forgotten_wakes_no_one_and_the_keys_are_bounded() {
        let rig = quiet_rig();
        let old: Vec<String> = (0..70).map(|at| format!("$old{at}")).collect();
        rig.traces[ANN].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": old, "at": rig.now().to_rfc3339() }));
        rig.with_state(|state| state.handled_mentions = (0..70).map(|at| format!("ann:$old{at}")).collect());
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
        assert_eq!(rig.store.state.borrow().as_ref().unwrap().handled_mentions.len(), MENTIONS_KEPT, "the handled keys keep their bound");
        rig.finish_turn(ANN);
        rig.with_state(|state| state.handled_mentions.clear());
        rig.advance(31 * 60);
        rig.beat_fell();
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "the line is older than the window: no key to remember it, and it is no one's to take");
    }

    #[test]
    fn a_minds_line_in_another_room_does_not_close_this_rooms_floor() {
        let rig = quiet_rig();
        let elsewhere = ChatDelivery { room_alias: "#random:chat".into(), at_unix_ms: now_ms() - 1000, ..delivery(9, "@ann:chat", "something", &[]) };
        rig.say(ANN, elsewhere);
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "Ann spoke in #random, not in #general: she is still a candidate for the hello");
    }

    #[test]
    fn a_busy_or_braked_mind_is_never_picked_for_the_floor_and_a_line_to_a_busy_mind_is_not_the_floor() {
        let rig = quiet_rig();
        rig.in_a_turn(ANN);
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "Ann is in a turn: Bob takes it");
        let rig = quiet_rig();
        rig.control.braked.borrow_mut().push("ann".into());
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "Ann is braked: Bob takes it");
        let rig = quiet_rig();
        rig.in_a_turn(BOB);
        said_in_general(&rig, general(1, "@newcomer:chat", "Bob, hello?"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "a line that names Bob is Bob's, even while he is busy: Ann is not picked for it");
    }

    #[test]
    fn the_lines_the_heartbeat_woke_her_for_are_read_from_her_own_handled_keys() {
        let rig = quiet_rig();
        said_in_general(&rig, general(1, "@newcomer:chat", "hello everyone!"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
        let state = rig.store.state.borrow().clone().unwrap();
        assert_eq!(woken_for(&state, "ann"), vec!["$e1".to_owned()], "the hello that woke her");
        assert!(woken_for(&state, "bob").is_empty(), "not the Mind who was not woken for it");
    }

    #[test]
    fn a_minds_own_line_a_notice_an_edit_a_tag_or_an_operator_opens_no_floor() {
        for (line, why) in [
            (general(1, "@ann:chat", "hello everyone!"), "a Mind's line"),
            (ChatDelivery { form: Form::Notice, ..general(2, "@newcomer:chat", "hello everyone!") }, "a notice"),
            (ChatDelivery { form: Form::Edit, ..general(3, "@newcomer:chat", "hello everyone!") }, "an edit"),
            (general(4, "@op:chat", "hello everyone!"), "the operator's line (a member's alone opens it)"),
        ] {
            let rig = quiet_rig();
            said_in_general(&rig, line);
            assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "{why}");
        }
        let rig = quiet_rig();
        said_in_general(&rig, ChatDelivery { mentions: vec!["@bob:chat".into()], ..general(5, "@newcomer:chat", "hello") });
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a line that tags one Mind is hers alone, not the floor's");
        let rig = quiet_rig();
        steward(&rig, BOB, "GameCult/Swarm", &["Zed"]);
        said_in_general(&rig, general(6, "@newcomer:chat", "is Zed down?"));
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "a line that names a project belongs to its steward, not the floor");
    }

    #[test]
    fn the_open_floor_is_judged_the_same_from_the_pending_lines_and_from_the_simulators_room() {
        // Never-acted Minds of the roster, eligible: the pick breaks to the lowest slug, in both.
        let who = |slug: &str, eligible: bool| (Addressee::new(&format!("@{slug}:chat"), [slug]), tempo::Standing { slug: slug.into(), eligible, waited_s: None, last_turn_ms: None, topic_permille: 0, addressed_by_member: false });
        let (zed, ann) = (who("zed", true), who("ann", true));
        let line = general(1, "@newcomer:chat", "hello everyone!");
        fn hear<'a>(minds: &[&'a (Addressee, tempo::Standing)], open: &[bool], line: &ChatDelivery) -> Vec<Hearer<'a>> {
            minds.iter().zip(open).map(|(mind, open)| Hearer { addressee: &mind.0, delivery: line.clone(), open: *open, standing: mind.1.clone() }).collect()
        }
        assert_eq!(floor_to(&hear(&[&zed, &ann], &[true, true], &line), Speaker::Member, BEAT_S), Some(1), "ann sorts before zed");
        assert_eq!(floor_to(&hear(&[&zed, &ann], &[true, false], &line), Speaker::Member, BEAT_S), Some(0), "a Mind for whom a Mind has spoken in the room is not a candidate");
        let busy = who("ann", false);
        assert_eq!(floor_to(&hear(&[&zed, &busy], &[true, true], &line), Speaker::Member, BEAT_S), Some(0), "a busy Mind is not picked");
        assert_eq!(floor_to(&hear(&[&zed, &ann], &[true, true], &line), Speaker::Mind, BEAT_S), None);
    }
    #[test]
    fn the_exchange_holds_to_the_millisecond_of_the_window() {
        let window = 30 * MINUTE;
        let line = |sender, at_ms| FactLine { sender, room: "#general:chat", at_ms };
        let in_exchange = |gap: u64| line_facts(&[line("@bob:chat", 0), line("@member:chat", gap)], "@bob:chat", &minds(), &[], window)[1].in_exchange;
        assert!(in_exchange(window), "a line exactly one window after hers is in her exchange");
        assert!(!in_exchange(window + 1));
    }

    #[test]
    fn the_mind_run_lapses_after_a_silence_longer_than_the_window_and_not_before() {
        let window = 30 * MINUTE;
        let line = |sender, at_ms| FactLine { sender, room: "#minds:chat", at_ms };
        let run = |gap: u64| {
            let lines = [line("@ann:chat", 0), line("@bob:chat", MINUTE), line("@ann:chat", 2 * MINUTE), line("@bob:chat", 3 * MINUTE), line("@ann:chat", 3 * MINUTE + gap)];
            line_facts(&lines, "@bob:chat", &minds(), &[], window)[4].mind_run
        };
        assert_eq!(run(window), 4, "a silence of exactly the window keeps the run");
        assert_eq!(run(window + 1), 0, "a longer one ends it, in a room no human speaks in");
    }

    #[test]
    fn her_own_rooms_are_read_from_her_mind_as_the_poll_reads_them_and_an_unreadable_mind_is_an_error() {
        let rig = quiet_rig();
        steward(&rig, BOB, "GameCult/Swarm", &[]);
        // Her mind refuses another instance's stewardship (ForeignInstance), so the poll's and the drain's readers cannot disagree on instance.
        let aliases = ["#SWARM:chat", "#general:chat", "!dm:chat"];
        let rooms = |down: bool| {
            let (calls, admits, reads, stewardship_down) = (Cell::new(0), Cell::new(0), Cell::new(0), Cell::new(down));
            own_rooms_among(&Counting { inner: &rig.minds[BOB], calls: &calls, admits: &admits, stewardship_reads: &reads, stewardship_down: &stewardship_down }, aliases)
        };
        assert_eq!(rooms(false).unwrap(), vec!["#SWARM:chat".to_owned()]);
        assert!(rooms(true).is_err(), "unread is an error the caller reports, not no rooms");
        rig.say(BOB, ChatDelivery { ..delivery(1, "@member:chat", "what a day", &[]) });
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "the poll reads the same room as hers");
    }
}

/// Soul R21 p1, pinned: a line the poll woke her for whose turn then failed stays pending, and the next poll wakes her for it again; it
/// does not wait for an unrelated start. Once her turn finishes the line (the drain acked it) she is not woken for it again.
#[test]
fn a_line_whose_turn_failed_wakes_her_again_on_the_next_poll_and_a_finished_one_does_not() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    rig.in_a_turn(ANN);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "her unit is running: the claim stands");
    rig.end_unit(ANN);
    rig.advance(120);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "her turn left the line pending: she is woken for it again");
    rig.finish_turn(ANN);
    rig.advance(120);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "the drain acked it: once per message holds");
}

/// A crash between the save of the claim and the start of her unit leaves a key and no turn.
#[test]
fn a_claim_saved_before_a_start_that_never_happened_does_not_strand_the_line() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    rig.with_state(|state| state.handled_mentions.push("ann:$e1".into()));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
}

#[test]
fn a_hello_whose_takers_turn_failed_is_not_barred_from_the_other_minds() {
    let rig = quiet_rig();
    wake_rule::said_in_general(&rig, wake_rule::general(1, "@newcomer:chat", "hello everyone!"));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    rig.end_unit(ANN);
    rig.advance(60);
    *rig.launcher.fail_for.borrow_mut() = Some(Slug("ann".into()));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] }, "Ann's turn failed and her unit will not start: Bob takes the hello");
}

/// The binding the live unit reads: the file store gives back the lines the poll recorded for her, and only hers.
#[test]
fn the_file_store_view_reads_the_lines_the_poll_recorded_for_her() {
    let dir = TempDir::new().unwrap();
    let store = FileStore::new(dir.path().join("heartbeat.cc"));
    assert!(HeartbeatView::woken_for(&store, "ann").unwrap().is_empty(), "no state yet: no claims");
    store.save(&HeartbeatState { last_beat_at: at(0), handled_mentions: vec!["ann:$e1".into(), "bob:$e2".into(), "ann:$e3".into()], last_turn_at: BTreeMap::new(), retired_slot_3: BTreeMap::new() }).unwrap();
    assert_eq!(HeartbeatView::woken_for(&store, "ann").unwrap(), ["$e1", "$e3"]);
    assert_eq!(HeartbeatView::woken_for(&store, "bob").unwrap(), ["$e2"]);
}

/// An unreadable state is an error to the drain, never no claims.
#[test]
fn the_file_store_view_fails_on_an_unreadable_state() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("heartbeat.cc");
    std::fs::write(&path, b"not a cultcache file").unwrap();
    assert!(HeartbeatView::woken_for(&FileStore::new(path), "ann").is_err());
}

/// Soul s4 release-regives-answered-hello: she decided the hello, but an older room's failed turn holds the ack below it, so it is
/// still pending in her queue. Her trace says it is hers and done; the poll does not read "still pending" as "her turn left it".
#[test]
fn a_hello_she_decided_whose_ack_is_held_is_not_given_to_a_second_mind() {
    let rig = quiet_rig();
    wake_rule::said_in_general(&rig, wake_rule::general(1, "@newcomer:chat", "hello everyone!"));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    rig.end_unit(ANN);
    rig.traces[ANN].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": ["$e1"], "at": rig.now().to_rfc3339() }));
    assert!(!rig.chats[ANN].deliveries.borrow().is_empty(), "the ack is held: the hello is still in her queue");
    for _ in 0..5 {
        rig.advance(60);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "decided by her trace: not hers again, not Bob's");
    }
}

/// A line her trace holds decided is not woken for again however long the mouth keeps it; one it does not hold is.
#[test]
fn only_her_trace_decides_whether_a_line_is_woken_for() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    rig.end_unit(ANN);
    rig.traces[ANN].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": ["$e1"], "at": rig.now().to_rfc3339() }));
    rig.advance(120);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "decided");
    rig.say(ANN, delivery(2, "@op:chat", "Ann, again", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "a new line is not");
}

/// A trace the poll cannot read decides nothing: she is not woken on a guess, and the poll says so.
#[test]
fn an_unreadable_trace_wakes_no_one_and_is_noted() {
    let rig = quiet_rig();
    rig.traces[ANN].unreadable.set(true);
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] });
    assert!(rig.notes().iter().any(|note| note.contains("trace unread")), "{:?}", rig.notes());
}

/// Soul s4 outage-rewake-floods-records: a wake whose turn failed is waited out, 20 s doubling with each failure in a row her trace
/// holds, up to the beat, instead of failing every poll.
#[test]
fn a_wake_that_failed_is_waited_out_by_the_failures_in_a_row_up_to_the_beat() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    for run in 1..=9u32 {
        rig.fail_turn(ANN);
        let wait = (20i64 << (run - 1)).min(i64::from(BEAT_S));
        rig.advance(wait - 1);
        rig.beat_fell();
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "failure {run}: still waiting out {wait} s");
        rig.advance(1);
        rig.beat_fell();
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] }, "failure {run}: {wait} s passed");
    }
    assert_eq!(rig.launched().len(), 10);
    rig.finish_turn(ANN);
    rig.advance(1);
    rig.beat_fell();
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "decided: the run ends");
}

/// A Mind that is waiting out failures passes the open floor on, as one whose start failed does.
#[test]
fn a_mind_waiting_out_failures_passes_the_hello_to_the_other() {
    let rig = quiet_rig();
    rig.fail_turn(ANN);
    wake_rule::said_in_general(&rig, wake_rule::general(1, "@newcomer:chat", "hello everyone!"));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("bob".into())] });
}

/// Soul's p5: a hello she decided is decided, whatever her record also holds: her claim stands when her unit ends, no second Mind is given it, and
/// nothing starts her again for it. A record's `owed` list is read by no one.
#[test]
fn a_hello_she_decided_is_not_given_to_a_second_mind_and_starts_no_one() {
    let rig = quiet_rig();
    wake_rule::said_in_general(&rig, wake_rule::general(1, "@newcomer:chat", "hello everyone!"));
    rig.poll();
    rig.end_unit(ANN);
    rig.traces[ANN].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": ["$e1"], "owed": [{ "id": "l$e1:s0", "room": "#general:chat", "text": "hi" }], "at": rig.now().to_rfc3339() }));
    rig.advance(60);
    let Outcome::Polled { launched } = rig.poll() else { panic!("held") };
    assert_eq!(launched, vec![], "no one is started, and no one is given the hello");
    assert_eq!(rig.store.state.borrow().clone().unwrap().handled_mentions, ["ann:$e1"], "her claim stands");
}

/// Soul's S12: a claim survives a trace that cannot be read, so the line is not given on a guess.
#[test]
fn a_claim_survives_a_trace_that_cannot_be_read() {
    let rig = quiet_rig();
    wake_rule::said_in_general(&rig, wake_rule::general(1, "@newcomer:chat", "hello everyone!"));
    rig.poll();
    rig.end_unit(ANN);
    rig.traces[ANN].unreadable.set(true);
    rig.advance(60);
    let Outcome::Polled { launched } = rig.poll() else { panic!("held") };
    assert_eq!(launched, vec![]);
    assert_eq!(rig.store.state.borrow().clone().unwrap().handled_mentions, ["ann:$e1"]);
}

/// Soul's p7: the beat waits out a Mind's failed wakes as the poll does.
#[test]
fn the_beat_does_not_start_a_mind_that_is_cooling() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    rig.poll();
    rig.fail_turn(ANN);
    rig.advance(5);
    let now = rig.now();
    rig.with_state(|state| {
        state.last_beat_at = now - Duration::seconds(i64::from(BEAT_S) + 1);
        state.last_turn_at.insert("bob".into(), now);
    });
    let Outcome::Polled { launched } = rig.poll() else { panic!("held") };
    assert!(!launched.iter().any(|slug| slug.0 == "ann"), "{launched:?}");
}

/// A record that holds a send in `owed` wakes no one: nothing settles such a list now, so a poll that started her for it would start her forever.
/// Every poll over half an hour, with nothing new arriving, starts her never (the beat's turn for the others aside).
#[test]
fn t_l3_an_owed_list_in_her_trace_starts_no_one() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    rig.poll();
    rig.end_unit(ANN);
    rig.traces[ANN].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": ["$e1"], "owed": [{ "id": "l$e1:s0", "room": "!op", "text": "On it." }], "at": rig.now().to_rfc3339() }));
    for minute in 1..=29 {
        rig.advance(60);
        let Outcome::Polled { launched } = rig.poll() else { panic!("held") };
        assert!(!launched.iter().any(|slug| slug.0 == "ann"), "minute {minute}: {launched:?}");
        rig.end_unit(ANN);
    }
}

/// A send settled starts no one.
#[test]
fn t_l3_a_send_settled_starts_no_one() {
    let rig = quiet_rig();
    rig.traces[ANN].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": ["$e1"], "posted": [{ "event": "$sent-1", "room": "!op", "text": "On it." }], "at": rig.now().to_rfc3339() }));
    rig.advance(60);
    let Outcome::Polled { launched } = rig.poll() else { panic!("held") };
    assert!(launched.is_empty(), "{launched:?}");
}

/// Soul s7 pins-on-new-lines. A line that wakes her and her trace does not hold decided starts her by the wake rule, which writes the claim for
/// the line, whatever an older record of hers holds in `owed`.
#[test]
fn t_l3_a_new_waking_line_is_woken_for_by_the_wake_rule_with_an_owed_list_in_her_trace() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    rig.poll();
    rig.end_unit(ANN);
    rig.traces[ANN].rows.borrow_mut().push(serde_json::json!({ "rooms": [], "held": ["$e1"], "owed": [{ "id": "l$e1:s0", "room": "!op", "text": "On it." }], "at": rig.now().to_rfc3339() }));
    rig.say(ANN, delivery(2, "@op:chat", "Ann, again", &[]));
    rig.advance(60);
    let Outcome::Polled { launched } = rig.poll() else { panic!("held") };
    assert_eq!(launched, vec![Slug("ann".into())]);
    assert!(rig.store.state.borrow().clone().unwrap().handled_mentions.contains(&"ann:$e2".to_owned()), "the new line's claim is written: the wake rule started her");
}

/// A start the day cap held writes no wake record and decides no line, so the poll would start her unit for the same undecided line at
/// every poll. The drain alone says whether she is held; the poll only backs off by her held starts as by failed wakes (20 s, doubling to
/// the beat). A row's `until` is no authority: a far-future one, written by anyone, holds her no longer than the backoff. A start after
/// the backoff is made, so a raised cap releases her within a beat.
#[test]
fn t_h4_held_starts_back_off_like_failures_and_never_hold_her_for_a_day() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    let t0 = rig.now();
    let far = (t0 + Duration::days(300)).to_rfc3339();
    let mut launches: Vec<i64> = vec![];
    for _ in 0..360 {
        rig.advance(10);
        let Outcome::Polled { launched } = rig.poll() else { panic!("polled") };
        if launched.iter().any(|slug| slug.0 == "ann") {
            launches.push((rig.now() - t0).num_seconds());
            rig.end_unit(ANN);
            // What the drain does at a start it holds: appends a row of its own, at the place the trace has reached.
            let mut rows = rig.traces[ANN].rows.borrow_mut();
            let seq = rows.len();
            rows.push(serde_json::json!({ "held_by": "day_cap", "spent": 3.2, "cap": 3.0, "until": far, "at": rig.now().to_rfc3339(), "seq": seq }));
        }
    }
    let gaps: Vec<i64> = launches.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert_eq!(gaps, [20, 40, 80, 160, 320, 640, 900, 900].map(i64::from), "{launches:?}: each held start waits the failure backoff, to the beat");
    assert_eq!(launches.len(), 9, "an hour of held starts costs nine unit starts, not 360: {launches:?}");
}

/// W2: lines that reach a Mind whose wake is open are the wake's, read from the mouth by the wake itself. The heartbeat starts no second unit for
/// them, writes no claim for them, and does not wake her for them once her unit has ended with her trace holding them decided.
#[test]
fn lines_that_reach_a_mind_with_a_wake_open_start_no_second_unit_and_claim_nothing() {
    let rig = quiet_rig();
    rig.say(ANN, delivery(1, "@op:chat", "Ann, please", &[]));
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![Slug("ann".into())] });
    rig.in_a_turn(ANN);
    for seq in 2..=4 {
        rig.say(ANN, delivery(seq, "@op:chat", "Ann, and again", &[]));
        rig.advance(60);
        assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "her unit is active: line {seq} is her wake's, and starts nothing");
    }
    assert_eq!(rig.launched(), vec![Slug("ann".into())], "one start, one unit");
    assert_eq!(rig.store.state.borrow().clone().unwrap().handled_mentions, ["ann:$e1"], "no claim was written for the lines her wake took");
    rig.finish_turn(ANN);
    rig.advance(120);
    assert_eq!(rig.poll(), Outcome::Polled { launched: vec![] }, "her wake decided them all: nothing wakes her again");
}

#[test]
fn woke_busy_race_releases_open_floor_claim_for_next_idle_mind_and_persists_rollback() {
    struct RacingLauncher {
        ann_checks: Cell<u32>,
        bob_busy: Cell<bool>,
        started: RefCell<Vec<Slug>>,
    }

    impl Launcher for RacingLauncher {
        fn alive(&self, instance: &Slug, _turn: RunTurn) -> bool {
            if instance.0 == "ann" {
                let n = self.ann_checks.get() + 1;
                self.ann_checks.set(n);
                // Idle during initial row scan (n == 1), becomes Busy by the time `wake()` checks (n >= 2).
                n >= 2
            } else {
                self.bob_busy.get()
            }
        }

        fn start(&self, instance: &Slug, _turn: RunTurn) -> Result<()> {
            self.started.borrow_mut().push(instance.clone());
            Ok(())
        }
    }

    let rig = quiet_rig();
    let msg = wake_rule::general(1, "@newcomer:chat", "hello everyone!");
    wake_rule::said_in_general(&rig, msg);

    let launcher = RacingLauncher {
        ann_checks: Cell::new(0),
        bob_busy: Cell::new(false),
        started: RefCell::new(Vec::new()),
    };
    let seats: Vec<Seat> = rig
        .config
        .personas
        .iter()
        .enumerate()
        .map(|(i, who)| Seat {
            who: who.clone(),
            mind: &rig.minds[i],
            chat: &rig.chats[i],
            trace: &rig.traces[i],
        })
        .collect();
    let organs = Organs {
        seats: &seats,
        control: &rig.control,
        launcher: &launcher,
        clock: &rig.clock,
        store: &rig.store,
    };

    // Case 1: Ann becomes Busy inside `wake()` -> claim is rolled back and Bob takes the open floor in the same poll.
    let outcome = poll(&organs, &rig.config).unwrap();
    assert_eq!(outcome, Outcome::Polled { launched: vec![Slug("bob".into())] });
    assert_eq!(*launcher.started.borrow(), vec![Slug("bob".into())]);
    let saved = rig.store.state.borrow().clone().unwrap();
    assert!(
        !saved.handled_mentions.iter().any(|k| k.starts_with("ann:")),
        "ann's Busy claim must not remain persisted: {:?}",
        saved.handled_mentions
    );
    assert_eq!(saved.handled_mentions, vec!["bob:$e1".to_string()]);
    assert_eq!(saved.last_turn_at.get("bob"), Some(&rig.now()));
    assert_ne!(saved.last_turn_at.get("ann"), Some(&rig.now()));

    // Case 2: Both Ann (races to Busy) and Bob (already Busy) cannot start -> persisted state rolls back to empty
    // so the message is not silently dropped for the exchange window.
    let rig2 = quiet_rig();
    let msg2 = wake_rule::general(2, "@newcomer:chat", "anyone around?");
    wake_rule::said_in_general(&rig2, msg2);
    let launcher2 = RacingLauncher {
        ann_checks: Cell::new(0),
        bob_busy: Cell::new(true),
        started: RefCell::new(Vec::new()),
    };
    let seats2: Vec<Seat> = rig2
        .config
        .personas
        .iter()
        .enumerate()
        .map(|(i, who)| Seat {
            who: who.clone(),
            mind: &rig2.minds[i],
            chat: &rig2.chats[i],
            trace: &rig2.traces[i],
        })
        .collect();
    let organs2 = Organs {
        seats: &seats2,
        control: &rig2.control,
        launcher: &launcher2,
        clock: &rig2.clock,
        store: &rig2.store,
    };
    let outcome2 = poll(&organs2, &rig2.config).unwrap();
    assert_eq!(outcome2, Outcome::Polled { launched: vec![] });
    let saved2 = rig2.store.state.borrow().clone().unwrap();
    assert!(
        saved2.handled_mentions.is_empty(),
        "when Busy rollback leaves no winner, disk state must roll back too: {:?}",
        saved2.handled_mentions
    );
}
