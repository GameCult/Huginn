//! The Projector: her persona state and her room, turned into the lived stream a Persona continues.
//!
//! Two stages. The Select stage (`select`) is code: it decides what she can feel this turn and renders it as a typed
//! projection packet, deterministic for a seed. The narration (`narrate`) is one tool-less model call through the
//! connector that renders the packet as her first-person present under Huginn's own frame (`narrate::projector_frame`,
//! map section 16.3; the Persona stage's membrane stays Ghostlight's). Every knob of both is `persona-tuning.toml` (`tuning`), read at each
//! wake, its hash carried with the packet.
//!
//! The Projector shows her self and her room: her persona state and what the mouth showed. It reads her Mind for one thing
//! only, what moved in her domain lately (`domain`, map 16.22.2): her stewardships and campaigns through her read door, her
//! repos' pull requests on the forge, rendered by code as news, never as a task. Anything else she reads is the
//! Interpreter's read tools' (C3b), when wondering leads to reading.
//!
//! `project` is the experiment tool over both (`mind-persona project`): what Select would build from her real or a
//! hypothetical state, what the Projector would narrate, and with `Through::Persona` what she would answer in her own
//! prose and which of her drafts would be said (the Persona stage, C3b's first piece). `harness` runs `project`
//! over fixtures: one turn from a mocked room (`--room`), a plan of states by scenarios (`--batch`), and the cast of the
//! swarm taking turns in one simulated room (`--simulate`). It adds no second turn: every case is one `project`. Its organs are read-only by type: `PersonaSource` gets,
//! `MouthReader` reads pending chat, `DomainSource` reads her domain, `ReadSource` performs the reads she reaches for, `Model` asks. None of them can put, admit, send, ack or open a conversation, so
//! `project` cannot write and runs under a held brake.

pub mod harness;
mod commit;
mod domain;
mod exchange;
mod interpret;
mod narrate;
mod outcome;
mod read;
mod select;
mod simulate;
mod span;
mod tuning;
mod turn;

use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Utc};
use eureka_state::HuginnClient;
use huginn_mind::{Faculty, HuginnMindResponse, MindRefusal, PersonaPutOutcome, PipelineProvenance};
use serde_json::{Value, json};

use crate::address::{Addressee, is_for, localpart};
use crate::chat_client::{Chat, ChatPending, Form, ReplyLink};
use crate::heartbeat::HeartbeatView;

pub use domain::{DomainFacts, DomainSource, HttpForge, MindDomain};
pub use narrate::{Answer, Continued, Failed, KitModel, Model, Reasoning, Spent, Turn, connector_key};
pub use read::{LiveReads, ReadFailure, ReadFixture, ReadRequest, ReadSource};
pub use select::TurnKind;
pub(crate) use commit::apply as apply_commit;
pub(crate) use turn::{Mouth, Taken, history, take};
pub use tuning::{TUNING_FILE, TUNING_ROOT};

use narrate::{cap_prose, cap_words, distinct_2, field_names, heard_overlap, judge_prompt, judged, offers_options, persona_prompt, projector_prompt, word_budget, words};
use select::{History, Inputs, Packet, People, Replied, Room, RoomLine, select, turn_room};

/// The agent name on the connector's request ids.
const AGENT: &str = "mind-persona";
/// The judge passes at this share of narrations attributed to the right packet.
const JUDGE_PASS: f64 = 0.8;

/// Her persona state, read and never put.
pub trait PersonaSource {
    /// Her persona state and the receipt it was stored under.
    fn persona(&self) -> Result<(Value, String)>;
}

/// Her persona state from her daemon.
pub struct HuginnPersonaSource {
    client: HuginnClient,
}

impl HuginnPersonaSource {
    pub fn new(client: HuginnClient) -> Self {
        Self { client }
    }
}

impl PersonaSource for HuginnPersonaSource {
    fn persona(&self) -> Result<(Value, String)> {
        match self.client.persona_get().map_err(|_| anyhow!("the mind could not be asked for the persona"))? {
            HuginnMindResponse::Persona(Some(view)) => Ok((view.value, view.receipt_id)),
            HuginnMindResponse::Persona(None) => bail!("the mind holds no persona state"),
            _ => bail!("the mind answered the persona request with something else"),
        }
    }
}

/// How a put of her persona state was answered.
#[derive(Debug, PartialEq, Eq)]
pub enum Put {
    Committed,
    /// The stored document is not the one she was read at.
    Stale,
    /// Refused for another reason, named.
    Refused(String),
}

/// Her persona state, read and put: what a drain acts through. `project` holds `PersonaSource` alone and cannot put.
pub trait PersonaStore: PersonaSource {
    /// Replace her persona document whole under the `updatedAt` she was read at; `session` names the turn.
    fn put(&self, state: &Value, expected_updated_at: Option<&str>, session: &str) -> Result<Put>;
}

impl PersonaStore for HuginnPersonaSource {
    fn put(&self, state: &Value, expected_updated_at: Option<&str>, session: &str) -> Result<Put> {
        let short = |text: &str| eureka_pipeline::Short(text.to_owned());
        let provenance = PipelineProvenance { faculty: Faculty::Member, agent: short(AGENT), session: short(session), tool: short(AGENT), imported_from: None };
        match self.client.persona_put(provenance, state.clone(), expected_updated_at.map(str::to_owned)).map_err(|_| anyhow!("the mind could not be asked to put the persona"))? {
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Committed { .. }) => Ok(Put::Committed),
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Refused(MindRefusal::PersonaStale { .. })) | HuginnMindResponse::Refused(MindRefusal::PersonaStale { .. }) => Ok(Put::Stale),
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Refused(refusal)) | HuginnMindResponse::Refused(refusal) => Ok(Put::Refused(format!("{refusal:?}"))),
            _ => bail!("the mind answered the persona put with something else"),
        }
    }
}

/// The mouth, read: pending deliveries and the room tail, which acks nothing. The only chat port `project` holds.
pub trait MouthReader {
    fn pending(&self) -> Result<ChatPending>;
}

impl<T: Chat> MouthReader for T {
    fn pending(&self) -> Result<ChatPending> {
        Chat::pending(self, 0)
    }
}

/// What `project` reads through. Each is a read-only port by type: holding an `Organs`, no code can send, ack or open
/// a conversation, or put her state.
///
/// ```compile_fail
/// fn acks(organs: &mind_body::projection::Organs) {
///     organs.chat.unwrap().ack(1).unwrap();
/// }
/// ```
///
/// ```compile_fail
/// fn sends(organs: &mind_body::projection::Organs, request: &mind_body::chat_client::ChatSendRequest) {
///     organs.chat.unwrap().send(request).unwrap();
/// }
/// ```
pub struct Organs<'a> {
    /// Her stored state; not asked when the request carries a state.
    pub persona: Option<&'a dyn PersonaSource>,
    /// The mouth, for the room; none shows no room.
    pub chat: Option<&'a dyn MouthReader>,
    /// The heartbeat's addressing table, read-only: her names and her projects' names, the ones the heartbeat woke her
    /// by. None, or a table without her, addresses her by her own names only, and the report says so.
    pub addressing: Option<&'a dyn HeartbeatView>,
    /// The Projector and the judge; required for renders.
    pub model: Option<&'a dyn Model>,
    /// Her domain: her mind through her read door and the forge, live; a fixture's facts in a harness run. None, and the
    /// packet has no domain section, and the report says so.
    pub domain: Option<&'a dyn DomainSource>,
    /// What performs the reads her prose reaches for (map 16.22.3): her mind through her read door, the forge and the web
    /// live; a fixture's recorded reads in a harness run. None, and she cannot read this turn, and is told so.
    pub reads: Option<&'a dyn ReadSource>,
}

/// One thing she can do this turn, typed by what it does (map 16.6, 16.18). Derived by `affordances` from what the turn
/// actually holds, never written in state or in guidance, nor taken from what the request asks for (map 16.19.5), so she
/// is never told she can do what this turn cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Affordance {
    /// The room reaches her as typed lines: the mouth's `RoomLine` carries text only, and Select renders no images.
    Perceive,
    /// She sends a draft of hers in the turn's room (`interpret`).
    Speak,
    /// She leaves Self a note, recorded in her turn's record for Self's inbox (map 16.18). Not a write: it builds, changes
    /// and ships nothing (16.19.6).
    Suggest,
    /// She reads what her thought reaches for (map 16.22.3): her mind, her domain, a GameCult repo, a web address in front
    /// of her. Code performs it; she goes on from what she read. Not a write: it builds, changes and ships nothing.
    Read,
    /// A test's stand-in for the first affordance that builds, changes or ships something (map 16.19.6): none exists yet.
    #[cfg(test)]
    TestWrite,
}

impl Affordance {
    /// Whether it builds, changes or ships anything in the world. None does yet: the match is exhaustive, so the day a
    /// write affordance is added it must answer here, and the body line's "nothing she does here builds…" goes with it.
    pub(crate) fn writes(self) -> bool {
        match self {
            Self::Perceive | Self::Speak | Self::Suggest | Self::Read => false,
            #[cfg(test)]
            Self::TestWrite => true,
        }
    }
}

/// What this turn can do, from what it holds (map 16.19.5):
/// - `Perceive` when the room was read: the mouth's read returned (a harness fixture's and the simulated room's always
///   do). A failed read, or no mouth, and no room reaches her.
/// - `Speak` when the turn has a port her words go out through and a step that sends them: a mouth (the live mouth the
///   commit sends through, a fixture's, or the simulated room), a room to speak in (`select::turn_room`, the only one the
///   Interpreter lets her speak in), and the Interpreter running this turn. A run that stops at the Projector or the
///   Persona says nothing, and its packet says she can say nothing.
/// - `Suggest` when the Interpreter runs this turn: its report is the turn's record and carries `suggestions[]` (map
///   16.19.5); no room is needed.
///
/// - `Read` when the Interpreter runs this turn and a reader is configured: what her thought reaches for is read by code
///   (map 16.22.3).
pub(crate) fn affordances(organs: &Organs, read: bool, room: Option<&str>, through: Through) -> Vec<Affordance> {
    let interprets = through == Through::Interpreter;
    let speaks = organs.chat.is_some() && room.is_some() && interprets;
    let reads = organs.reads.is_some() && interprets;
    [(read, Affordance::Perceive), (speaks, Affordance::Speak), (interprets, Affordance::Suggest), (reads, Affordance::Read)].into_iter().filter_map(|(can, affordance)| can.then_some(affordance)).collect()
}

/// How far a render runs: the Projector's narration, or on through the Persona stage to her prose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Through {
    #[default]
    Projector,
    Persona,
    /// On through the Interpreter's speech step: what she says aloud, decided from her prose (`interpret`).
    Interpreter,
}

/// What to project.
pub struct Request {
    pub instance: String,
    pub kind: TurnKind,
    /// A hypothetical state in place of the stored one.
    pub state: Option<Value>,
    /// The room the turn is in; none is every room of hers.
    pub room: Option<String>,
    pub seed: u64,
    /// None builds the packet only. Some(k) narrates k successive turns of the same state, each seeded `seed + i` and
    /// each under the freshness the ones before it leave.
    pub renders: Option<usize>,
    /// A second state: renders both and asks the judge which narration came from which.
    pub judge_against: Option<Value>,
    pub operators: Vec<String>,
    /// The Matrix ids of the swarm's Minds: their bonds name them by localpart; anyone else is keyed by full id.
    pub minds: Vec<String>,
    /// Her own Matrix id. Required: without it her own lines would read as said to her.
    pub own_sender: String,
    pub tuning: PathBuf,
    pub through: Through,
    /// When she last heard from people (Matrix id, unix ms) beyond the room's tail: a fixture's table. Empty live.
    pub last_heard: Vec<(String, u64)>,
    /// The ids each earlier projection selected, oldest first, for freshness: read from her records (`turn::history`).
    pub recent: Vec<Vec<String>>,
    /// The rooms that are hers, by the key the lines carry: live from `heartbeat::own_rooms` (the rooms named for her stewarded repos), simulated from the plan.
    pub own_rooms: Vec<String>,
    /// The record of her last turn, which her packet opens with what came of (`outcome::outcome_of`): the Interpreter's
    /// decision under `interpreter` and the receipts of the lines that went out under `posted`, or `failed`. Read from her
    /// records (`turn::history`); a harness run takes a fixture's (`--last-outcome`).
    pub last_outcome: Option<Value>,
    /// When she last woke: her domain's window opens there, held to at least a day and at most a week (map 16.22.2). Read
    /// from her records (`turn::history`); none is a week.
    pub last_wake: Option<DateTime<Utc>>,
    /// Her earlier turn records, oldest first: her trace live, the run's list simulated, both read by `turn::history`. What
    /// she has said and read in this conversation is read from them (`exchange::exchange_of`, map 16.24.1).
    pub records: Vec<Value>,
}

/// Her addressee: the heartbeat's row for her when its table holds one, else her own names (handle and public name).
/// Her addressee and where it came from: `{source, why, written_at, age_minutes}`. The heartbeat's row when its table
/// holds one; else her own names (handle and public name), with why: no store configured, no heartbeat file, a file
/// that could not be read, or a table without her row. The table's age is the store's last write: under a held swarm
/// brake the heartbeat does not poll, so an old table is a stale one.
pub(crate) fn own_addressee(addressing: Option<&dyn HeartbeatView>, own_sender: &str, public_name: &str, now: DateTime<Utc>) -> (Addressee, Value) {
    let written_at = addressing.and_then(HeartbeatView::written_at);
    let age = written_at.map(|at| (now - at).num_minutes());
    let report = |source: &str, why: &str| json!({ "source": source, "why": why, "written_at": written_at.map(|at| at.to_rfc3339()), "age_minutes": age });
    let table = addressing.map(|view| view.addressing());
    if let Some(Ok(Some(table))) = &table
        && let Some(row) = table.minds.iter().find(|row| row.matrix_id() == own_sender)
    {
        return (row.clone(), report("heartbeat", "her row in the heartbeat's addressing table"));
    }
    let why = match (&table, written_at) {
        (None, _) => "no heartbeat addressing is configured (MIND_HEARTBEAT_STATE is not set)".to_owned(),
        (Some(Err(fault)), _) => format!("the heartbeat addressing could not be read: {fault:#}"),
        (Some(Ok(Some(_))), _) => "the heartbeat's addressing table has no row for her".to_owned(),
        (Some(Ok(None)), None) => "there is no heartbeat file".to_owned(),
        (Some(Ok(None)), Some(_)) => "the heartbeat file holds no addressing table".to_owned(),
    };
    (Addressee::new(own_sender, [localpart(own_sender), public_name]), report("own names only", &why))
}

/// What moved in her domain since her last wake, as lines, and what the read did: from when, how many lines, the repos it
/// skipped (archived, not found, moved), or why it failed. A failed read shows her nothing and says so here; it is never
/// rendered as nothing having moved (map 16.22.2).
fn read_domain(source: Option<&dyn DomainSource>, last_wake: Option<DateTime<Utc>>, now: DateTime<Utc>, names: &domain::Names) -> (Option<domain::Digest>, Value) {
    let since = domain::since(last_wake, now);
    let Some(source) = source else {
        return (None, json!({ "read": false, "why": "no domain source is configured" }));
    };
    match source.read(since, now) {
        Ok(facts) => {
            let digest = domain::digest(&facts, since, last_wake, now, names);
            let report = json!({ "read": true, "since": digest.since.to_rfc3339(), "items": digest.items.len(), "skipped": facts.skipped });
            (Some(digest), report)
        }
        Err(fault) => (None, json!({ "read": false, "since": since.to_rfc3339(), "why": format!("{fault:#}") })),
    }
}

/// The room through the mouth's pending read, which acks nothing: new messages and the tail, own lines kept for the
/// Select stage to drop. A refusal is reported, never hidden.
fn read_room(chat: &dyn MouthReader, request: &Request, own: &Addressee) -> (Room, Value) {
    let pending = match chat.pending() {
        Ok(pending) => pending,
        Err(fault) => return (Room { here: request.room.clone(), last_heard: request.last_heard.clone(), own: request.own_rooms.clone(), ..Room::default() }, json!({ "read": false, "why": format!("{fault:#}") })),
    };
    // One key names a room everywhere: the one the tail carries, the alias for a public room and the id for a direct
    // message (the mouth's alias of a direct room is its id). No table in her body maps a public room's id to its
    // alias, so a public room given by its id matches nothing, and the report says so rather than guessing.
    let here = request.room.clone();
    let wanted = |room: &str| here.as_deref().is_none_or(|here| here == room);
    let messages: Vec<RoomLine> = pending
        .deliveries
        .iter()
        .filter(|delivery| delivery.form == Form::Message && wanted(&delivery.room_alias))
        .map(|delivery| RoomLine {
            room: delivery.room_alias.clone(),
            sender: delivery.sender.clone(),
            display: delivery.sender_display.clone(),
            text: delivery.text.clone(),
            at_ms: delivery.at_unix_ms,
            // The heartbeat's rule, the one that woke her: never a second opinion here. A human's line in
            // her own room always wakes her, so it is to her, as a direct message is (the plan's or unit's `own_rooms`).
            to_her: is_for(own, delivery) || (request.own_rooms.contains(&delivery.room_alias) && delivery.sender != request.own_sender && !request.minds.contains(&delivery.sender)),
            event: delivery.event_id.clone(),
            reply: replied(&delivery.reply_to),
        })
        .collect();
    let tail: Vec<RoomLine> = pending
        .tail
        .iter()
        .flatten()
        .filter(|line| line.form == Form::Message && wanted(&line.room))
        .map(|line| RoomLine { room: line.room.clone(), sender: line.sender.clone(), display: String::new(), text: line.body.clone(), at_ms: line.at_unix_ms, to_her: false, event: line.event_id.clone(), reply: replied(&line.reply_to) })
        .collect();
    let mut report = json!({ "read": true, "messages": messages.len(), "tail": tail.len(), "tail_gaps": pending.tail_gaps });
    if let Some(here) = &here
        && messages.is_empty()
        && tail.is_empty()
        && here.starts_with('!')
    {
        report["why"] = json!("no line carries this room id: a public room is named by its alias (#name:server), a direct message by its id");
    }
    let direct = pending.deliveries.iter().filter(|delivery| delivery.is_direct).map(|delivery| delivery.room_alias.clone()).collect();
    (Room { messages, tail, here, last_heard: request.last_heard.clone(), direct, own: request.own_rooms.clone() }, report)
}

/// The line a reply answers, as the mouth quoted it within its contract; a dropped link is no reply (`ReplyLink::quote`).
fn replied(link: &ReplyLink) -> Option<Replied> {
    link.quote().map(|quote| Replied { event: quote.event_id.clone(), sender: quote.sender.clone(), text: quote.excerpt.clone(), at_cap: quote.at_cap })
}

fn packet_json(packet: &Packet) -> Value {
    json!({
        "kind": packet.kind,
        "seed": packet.seed,
        "lens": packet.lens,
        "present": packet.present,
        "selected": packet.selected,
        // Each section's bytes under its own guard, and the sum the Projector is shown of her (map 16.19.4).
        "bytes": { "identity": packet.identity().len(), "outcome": packet.sections.outcome, "here": packet.sections.here, "body": packet.sections.body, "people": packet.sections.people, "domain": packet.sections.domain, "notes": packet.sections.notes, "total": packet.identity().len() + packet.context.len(), "stimulus": packet.stimulus.len(), "arrival": packet.arrival.len(), "heard": packet.heard.len() },
        "bound": packet.sections.bound,
        "overflow": packet.overflow,
        "clipped": packet.clipped,
        "name": packet.name,
        "voice": packet.voice,
        "affordances": packet.affordances,
        "amendable": packet.amendable,
        "quotable": packet.quotable,
        "memories": packet.memories,
        "domain": packet.domain,
        "domain_shown": packet.domain_shown,
        "in_view": packet.in_view,
        "context": packet.context,
        "stimulus": packet.stimulus,
        "arrival": packet.arrival,
        "speaking": packet.speaking,
        "heard": packet.heard,
    })
}

/// What of her last turn the packet's outcome guard left out (counted in its last line) is listed with what the record held
/// that she is not told (map 16.20.5, I16.11).
fn unshown_omitted(report: &mut Value, packet: &Packet) {
    if let Some(omitted) = report.get_mut("last_outcome").and_then(|last| last.get_mut("omitted")).and_then(Value::as_array_mut) {
        omitted.extend(packet.unshown.iter().map(|line| json!(format!("not shown past the outcome's guard: {line}"))));
    }
}

/// The root of one render's call ids, minted once per render. The kit's replay store binds an id to the one invocation
/// it first carried: the same bytes again get its first answer, any other bytes `ReplayConflict`. So no two calls may
/// share an id; and a turn's clock may be a fixture's, the same on every run, so the root takes the wall clock.
fn wake_id(instance: &str, tag: &str, seed: u64) -> String {
    format!("{AGENT}:{instance}:project:{tag}:{seed}:{}", Utc::now().timestamp_nanos_opt().unwrap_or_default())
}

/// One call's id under its render's root: its stage and the segment of her wake it serves (0 before any read, n after
/// the nth). The Interpreter appends its attempt (`interpret::decide_in`), so every call of a render has its own id.
fn call_id(wake: &str, stage: &str, segment: usize) -> String {
    format!("{wake}:{stage}:{segment}")
}

/// What a wake reads through (map 16.22.3): the port that performs her reads, and when her domain's window opened.
#[derive(Clone, Copy)]
struct Reading<'a> {
    source: &'a dyn ReadSource,
    since: DateTime<Utc>,
}

/// One render of one packet: the Projector's narration and, through the Persona stage, her prose over it, each its own
/// call with its usage. A failed call is a record with its reason and what it cost, never the end of the report.
///
/// Through the Interpreter, her wake is a loop (map 16.22.3): the Interpreter judges her newest segment; when it names a
/// read and the caps allow, code performs it, appends code's bridge with the result to her conversation, and the Persona
/// goes on from there, each request ending on that user text; the next call judges only the new segment. The decision
/// carries every segment's acts in order and every read (`reads`), which her next outcome lists without their content.
fn narrate_one(model: &dyn Model, instance: &str, packet: &Packet, tuning: &tuning::Tuning, tag: &str, through: Through, reading: Option<Reading>) -> Value {
    let ids: Vec<String> = packet.selected.iter().map(|pick| pick.id.clone()).collect();
    let wake_id = wake_id(instance, tag, packet.seed);
    let answer = match model.ask(&call_id(&wake_id, "projector", 0), &tuning.projector.model, &projector_prompt(packet, tuning), None) {
        Ok(answer) => answer,
        Err(failed) => return json!({ "seed": packet.seed, "lens": packet.lens, "selected": ids, "failed": failed.reason, "usage": failed.usage }),
    };
    let raw = answer.text;
    let budget = word_budget(packet.kind, tuning);
    let narration = cap_words(&raw, budget);
    let named: Vec<String> = packet.ids.clone();
    let mut render = json!({
        "seed": packet.seed,
        "lens": packet.lens,
        "selected": ids,
        "words": words(&narration),
        "cut_at_budget": words(&raw) > budget,
        "field_names": field_names(&narration, &named),
        "heard_overlap": heard_overlap(&narration, &packet.heard),
        "offers_options": offers_options(&narration),
        "usage": answer.usage,
        "narration": narration,
    });
    if through == Through::Projector {
        return render;
    }
    let mut turns = vec![Turn::User(persona_prompt(packet, &narration, tuning))];
    let first = match model.converse(&call_id(&wake_id, "persona", 0), &tuning.persona.model, &turns) {
        Ok(spoke) => spoke,
        Err(failed) => {
            render["persona"] = json!({ "failed": failed.reason, "usage": failed.usage });
            return render;
        }
    };
    // Never cut inside a draft (Soul's R5): a draft the cap cut off is told to her as unfinished, cut by the cap.
    let capped = cap_prose(&first.answer.text, tuning.persona.words);
    let mut prose = capped.text;
    let mut cut_drafts: Vec<String> = capped.cut_drafts;
    // Each continuation's call, its usage under `usage` so the report's totals count it (Soul: 72 of 76 calls counted).
    let mut continuations: Vec<Value> = Vec::new();
    render["persona"] = json!({ "words": words(&prose), "cut_at_budget": capped.cut, "usage": first.answer.usage, "prose": prose });
    if through != Through::Interpreter {
        return render;
    }
    turns.push(Turn::Assistant { text: prose.clone(), states: first.states });
    let her = packet.forms;
    let (mut from, mut before, mut read_texts, mut read_bytes) = (0usize, String::new(), Vec::<String>::new(), 0usize);
    let mut decision = interpret::decide(model, &call_id(&wake_id, "interpreter", 0), packet, &narration, &prose, tuning);
    let mut reads: Vec<Value> = Vec::new();
    let mut ended = None;
    while let (Some(reading), Some(read)) = (reading, decision.get("read").filter(|read| !read.is_null()).cloned()) {
        // Caps (map 16.22.3): reads a wake, bytes a wake, and her prose across segments at most twice her word budget. A
        // read is performed only when the reply after it can have her whole word budget inside that, so the overall cap
        // never cuts the reply short (Soul, F.1 r9).
        let words_left = (tuning.persona.words * 2).saturating_sub(words(&prose));
        let bytes_left = tuning.interpreter.wake_read_bytes.saturating_sub(read_bytes);
        if reads.len() >= tuning.interpreter.reads_per_wake || bytes_left == 0 || words_left < tuning.persona.words {
            let cap = if reads.len() >= tuning.interpreter.reads_per_wake { "reads_per_wake" } else if bytes_left == 0 { "wake_read_bytes" } else { "prose_words" };
            ended = Some(cap);
            // A read a cap refuses is recorded with what it was, and told to her next wake (`outcome`).
            let mut refused = decision["read_refused"].as_array().cloned().unwrap_or_default();
            refused.push(json!({ "read": read, "why": cap, "what": read["what"], "request": read["request"] }));
            decision["read_refused"] = json!(refused);
            break;
        }
        let Ok(request) = serde_json::from_value::<ReadRequest>(read["request"].clone()) else { break };
        let what = read["what"].as_str().unwrap_or_default().to_owned();
        let result = reading.source.read(&request, reading.since).map(|text| read::clipped(&text, tuning.interpreter.read_bytes.min(bytes_left)));
        let mut done = json!({ "n": reads.len() + 1, "kind": read["kind"], "target": read["target"], "request": read["request"], "what": what, "quote": read["quote"] });
        match &result {
            Ok(text) => {
                done["ok"] = json!(true);
                done["bytes"] = json!(text.len());
                // What it returned rides in the record: her side of the conversation shows it (K26).
                done["text"] = json!(text);
                read_bytes += text.len();
                read_texts.push(text.clone());
            }
            Err(why) => {
                done["ok"] = json!(false);
                done["failure"] = json!(why);
            }
        }
        reads.push(done);
        let bridge = read::bridge(her, &what, result.as_deref().map_err(|why| *why));
        turns.push(Turn::User(bridge.clone()));
        let continued = match model.converse(&call_id(&wake_id, "persona", reads.len()), &tuning.persona.model, &turns) {
            Ok(spoke) => spoke,
            Err(failed) => {
                decision["reads"] = json!(reads);
                decision["continuation_failed"] = json!({ "failed": failed.reason, "usage": failed.usage });
                break;
            }
        };
        let capped = cap_prose(&continued.answer.text, tuning.persona.words);
        let segment = capped.text;
        cut_drafts.extend(capped.cut_drafts);
        continuations.push(json!({ "usage": continued.answer.usage, "words": words(&segment), "cut_at_budget": capped.cut }));
        turns.push(Turn::Assistant { text: segment.clone(), states: continued.states });
        before = format!("{before}{}\n\n{bridge}\n\n", &prose[from..]);
        prose = format!("{prose}\n\n{segment}");
        from = prose.len() - segment.len();
        // Where her thought after the read begins: a draft before it was typed without the read (map 16.26).
        if let Some(done) = reads.last_mut() {
            done["after_byte"] = json!(from);
        }
        decision["reads"] = json!(reads);
        let wake = interpret::Wake { earlier: Some(&decision), from, read: &read_texts, before: &before };
        let next = interpret::decide_in(model, &call_id(&wake_id, "interpreter", reads.len()), packet, &narration, &prose, tuning, wake);
        // A failed call on a later segment fails that segment only: what was decided before it stands, and posts and
        // applies (Soul p5); the failure, with what it cost, is recorded beside it.
        if next.get("failed").is_some() {
            // Its own calls only: the earlier ones ride in `decision` already, so each is counted once.
            let before = decision["calls"].as_array().map_or(0, Vec::len);
            let own: Vec<Value> = next["calls"].as_array().into_iter().flatten().skip(before).cloned().collect();
            decision["later_failed"] = json!({ "segment": reads.len() + 1, "failed": next["failed"], "raw": next.get("raw"), "calls": own });
            break;
        }
        decision = next;
    }
    // A draft the cap cut off before it closed: never in her stream, and told to her as unfinished, cut by the cap.
    // Every draft the cap cut off: never in her stream, each told to her as cut by the length limit (`outcome`).
    if !cut_drafts.is_empty() && decision.get("failed").is_none() {
        decision["cut_by_cap"] = json!(cut_drafts);
    }
    if let Some(cap) = ended {
        decision["read_ended"] = json!(cap);
    }
    if !reads.is_empty() {
        decision["reads"] = json!(reads);
    }
    render["persona"]["prose"] = json!(prose);
    render["persona"]["words"] = json!(words(&prose));
    render["persona"]["segments"] = json!(1 + continuations.len());
    render["persona"]["continuations"] = json!(continuations);
    render["interpreter"] = decision;
    render
}

/// K successive turns over one state: each packet under the freshness the earlier ones left.
fn successive(inputs: &Inputs, tuning: &tuning::Tuning, renders: usize) -> Vec<Packet> {
    let mut history = inputs.history.clone();
    (0..renders)
        .map(|at| {
            let packet = select(&Inputs { seed: inputs.seed.wrapping_add(at as u64), history: &history, ..*inputs }, tuning);
            history.recent.push(packet.selected.iter().map(|pick| pick.id.clone()).collect());
            packet
        })
        .collect()
}

/// What Select builds, and with renders what the Projector narrates, as one JSON report. Writes nothing.
pub fn project(organs: &Organs, request: &Request, now: DateTime<Utc>) -> Result<Value> {
    if !request.own_sender.starts_with('@') || !request.own_sender.contains(':') {
        bail!("her own Matrix id (MIND_PERSONA_SELF_SENDER) is required: without it her own lines would read as said to her");
    }
    let loaded = tuning::load(&request.tuning)?;
    let tuning = &loaded.tuning;
    let (state, receipt) = match &request.state {
        Some(state) => (state.clone(), Value::Null),
        None => {
            let (state, receipt) = organs.persona.ok_or_else(|| anyhow!("no state was given and her persona cannot be read"))?.persona()?;
            (state, Value::String(receipt))
        }
    };
    let public_name = state.get("publicName").and_then(Value::as_str).unwrap_or_default().to_owned();
    let (own, addressing) = own_addressee(organs.addressing, &request.own_sender, &public_name, now);
    let (room, room_report) = match organs.chat {
        Some(chat) => read_room(chat, request, &own),
        None => (Room { here: request.room.clone(), last_heard: request.last_heard.clone(), own: request.own_rooms.clone(), ..Room::default() }, json!({ "read": false, "why": "no mouth is configured" })),
    };
    let people = People { operators: &request.operators, minds: &request.minds, own_sender: &request.own_sender };
    // Freshness, her own recent words and what came of her last turn come from trace v2, which the commit writes (C3c);
    // until then only what the caller carried from earlier turns of its own.
    let history = History { recent: request.recent.clone(), last: request.last_outcome.as_ref().and_then(outcome::outcome_of), ..History::default() };
    let names = domain::Names::of(&state, &people, &request.instance);
    let (digest, domain_report) = read_domain(organs.domain, request.last_wake, now, &names);
    let inputs = Inputs { kind: request.kind, state: &state, room: &room, history: &history, observation: None, people, now, seed: request.seed, affordances: &[], domain: digest.as_ref(), exchange: None };
    // Her side of this conversation, from her turn records (K26).
    let exchange = turn_room(&inputs).map(|here| exchange::exchange_of(&request.records, here, now, select::forms(&state)));
    let inputs = Inputs { exchange: exchange.as_ref(), ..inputs };
    let can = affordances(organs, room_report["read"] == true, turn_room(&inputs), request.through);
    let inputs = Inputs { affordances: &can, ..inputs };

    let mut report = json!({
        "instance": request.instance,
        "persona_receipt": receipt,
        "state": if request.state.is_some() { "given" } else { "stored" },
        "tuning": { "path": request.tuning.display().to_string(), "source": loaded.source, "sha256": loaded.sha256 },
        "room": room_report,
        "addressing": addressing,
        "domain": domain_report,
        "history": if request.recent.is_empty() { json!("none: freshness and her own recent words come from trace v2, which the commit writes (C3c)") } else { json!({ "recent_projections": request.recent.len() }) },
        // What she is told of her last turn, whole, and what of its record she is not told, and why.
        "last_outcome": history.last.as_ref().map_or_else(|| json!("none"), |last| json!({ "told": last.lines(select::forms(&state)), "omitted": last.omitted })),
    });
    let Some(renders) = request.renders else {
        let packet = select(&inputs, tuning);
        unshown_omitted(&mut report, &packet);
        report["packet"] = packet_json(&packet);
        return Ok(report);
    };
    let model = organs.model.ok_or_else(|| anyhow!("renders need the connector, and none is configured"))?;
    report["model"] = json!(tuning.projector.model);
    if request.through != Through::Projector {
        report["persona_model"] = json!(tuning.persona.model);
    }
    if request.through == Through::Interpreter {
        report["interpreter_model"] = json!(tuning.interpreter.model);
    }
    let packets = successive(&inputs, tuning, renders.max(1));
    unshown_omitted(&mut report, &packets[0]);
    report["packet"] = packet_json(&packets[0]);
    let reading = organs.reads.map(|source| Reading { source, since: domain::since(request.last_wake, now) });
    let narrations: Vec<Value> = packets.iter().map(|packet| narrate_one(model, &request.instance, packet, tuning, "a", request.through, reading)).collect();
    let texts = |narrations: &[Value]| narrations.iter().filter_map(|one| one["narration"].as_str().map(str::to_owned)).collect::<Vec<_>>();
    let failed = |narrations: &[Value]| narrations.iter().filter(|one| one.get("failed").is_some()).count();
    report["failed_renders"] = json!(failed(&narrations));
    report["distinct_2"] = json!(distinct_2(&texts(&narrations)));
    report["embedding_distance"] = json!("not measured: the daemon offers no embedding verb");
    let leaked = narrations.iter().any(|one| one["field_names"].as_array().is_some_and(|names| !names.is_empty()));
    report["field_names_found"] = json!(leaked);

    if let Some(other) = &request.judge_against {
        let other_inputs = Inputs { state: other, ..inputs };
        let others = successive(&other_inputs, tuning, renders.max(1));
        let other_narrations: Vec<Value> = others.iter().map(|packet| narrate_one(model, &request.instance, packet, tuning, "b", Through::Projector, None)).collect();
        let judging = wake_id(&request.instance, "judge", request.seed);
        let mut verdicts = Vec::new();
        let mut right = 0usize;
        for (at, (narration, truth)) in narrations.iter().map(|one| (one, 'A')).chain(other_narrations.iter().map(|one| (one, 'B'))).enumerate() {
            let (a, b) = (&packets[at % packets.len()], &others[at % others.len()]);
            // The two descriptions swap places on odd turns, so a judge that always answers one letter scores half.
            let swapped = at % 2 == 1;
            let (first, second) = if swapped { (b, a) } else { (a, b) };
            // A narration that failed has nothing to judge; it is counted under the renders' failures.
            let Some(text) = narration["narration"].as_str() else { continue };
            let answer = match model.ask(&call_id(&judging, "judge", at), &tuning.projector.model, &judge_prompt(first, second, text), None) {
                Ok(answer) => answer,
                Err(failed) => {
                    verdicts.push(json!({ "from": truth.to_string(), "failed": failed.reason, "usage": failed.usage }));
                    continue;
                }
            };
            let letter = judged(&answer.text).map(|letter| if swapped { if letter == 'A' { 'B' } else { 'A' } } else { letter });
            let correct = letter == Some(truth);
            right += usize::from(correct);
            verdicts.push(json!({ "from": truth.to_string(), "judged": letter.map(String::from), "correct": correct, "usage": answer.usage }));
        }
        // Accuracy over the verdicts the judge gave; a failed call is no verdict, and any failure fails the eval.
        let judged_count = verdicts.iter().filter(|verdict| verdict.get("failed").is_none()).count();
        let failures = verdicts.len() - judged_count + failed(&narrations) + failed(&other_narrations);
        let accuracy = right as f64 / judged_count.max(1) as f64;
        report["against"] = json!({ "packet": packet_json(&others[0]), "renders": other_narrations, "distinct_2": distinct_2(&texts(&other_narrations)) });
        report["judge"] = json!({ "accuracy": accuracy, "pass_at": JUDGE_PASS, "failures": failures, "passed": accuracy >= JUDGE_PASS && !leaked && failures == 0, "verdicts": verdicts });
    }
    report["renders"] = Value::Array(narrations);
    Ok(report)
}

#[cfg(test)]
mod tests;
