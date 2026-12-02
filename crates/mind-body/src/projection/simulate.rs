//! The swarm in one simulated room (`mind-persona project --simulate <plan>`): up to eight personas take turns, each turn one
//! wake (`wake`: the Projector and the Persona) and then the Interpreter step the drain takes after a completed wake
//! (`interpret_and_put`: two strict calls over her narration and prose, one per half of the sections, its deltas applied and put once), against that Mind's in-run
//! copy of her state. Nothing speaks in a wake (her agent does, and none runs here), so the room holds only the script's lines;
//! the report counts what the Interpreter changed instead.
//!
//! Who wakes is the heartbeat's: `heartbeat::wakes` over each persona's addressee as the
//! heartbeat's addressing table holds it (her stewarded projects' names included) when the plan names the table. The
//! beat is the heartbeat's too: when it falls, one Persona wakes, the winner of `tempo::pick`. Who wakes in a round is
//! decided from the room as the round opens, as one heartbeat poll decides from the pending it read: a line spoken by a
//! turn of this round wakes no one, and counts toward a cap, only from the next round. A persona takes at most one turn
//! a round, as the live heartbeat never starts a Mind whose unit is still running: in the room of her earliest waking
//! line. She reads only that room, and only that room is marked seen, so a line in another room that woke her wakes
//! her again next round: no line is seen without a turn that read it. The turns of a round go in an order drawn from
//! the seed, each against the room as it stands at that turn.
//!
//! What came of each of her turns opens her next packet (map 16.16): the run keeps each turn's record and the Interpreter's
//! receipt row, as her trace live, and her next turn reads what she is told from them (`turn::history`); a failed turn's
//! record is a failure, and an Interpreter that kept nothing is told as not kept.
//!
//! Her state moves during a run only by the Interpreter's deltas, applied by the commit's applier (`commit::apply`) and put to
//! her in-run copy (`InRun`, which refuses a stale put as the daemon does), as the drain puts them live. The review room
//! is taken as named, so identity changes are made as they would be where people see them; nothing is posted. The report
//! lists per wake the deltas by family, the intentions added or readied, the identity changes and what the guards refused.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use eureka_pipeline::Slug;
use serde::Deserialize;
use serde_json::{Value, json};

use super::narrate::MAX_OUTPUT_TOKENS;
use super::read::{self, ReadFailure, ReadRequest};
use super::harness::{Harness, Line, Message, OVERLAP_FLAG, cosine, pending_for, state_file, turn_markdown, usage_markdown, usage_total};
use super::select::Draw;
use super::tuning;
use super::turn::{history, last_wake};
use super::wake;
use super::{DomainFacts, DomainSource, MouthReader, Organs, PersonaSource, PersonaStore, Put, ReadFixture, ReadSource, Request, Through, TurnKind, heard_of, interpret_and_put};
use crate::address::{Addressee, is_for, localpart};
use crate::chat_client::ChatPending;
use crate::heartbeat::{Addressing, DEFAULT_BEAT_S, EXCHANGE_MINUTES, FactLine, FileStore, Hearer, HeartbeatView, LineFacts, Speaker, WakeCause, addressed_by_member, claimed, floor_to, line_facts, wakes};
use crate::tempo::{Standing, pick};

/// The most personas a simulation holds: the swarm.
const CAST_MAX: usize = 8;
/// How many transcript lines the report quotes as representative.
const REPRESENTATIVE_LINES: usize = 18;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SimFile {
    rounds: usize,
    #[serde(default = "one")]
    repeats: usize,
    #[serde(default)]
    seed: u64,
    /// The heartbeat's beat, in seconds of simulated time; 0 is no beat.
    #[serde(default = "beat_s")]
    beat_s: u32,
    #[serde(default = "two")]
    round_minutes: i64,
    /// She is in a room's exchange when she has spoken there within this many minutes before the line:
    /// others talking on does not keep her in it.
    #[serde(default = "exchange_minutes")]
    exchange_minutes: i64,
    start: DateTime<Utc>,
    rooms: Vec<String>,
    #[serde(default)]
    operators: Vec<String>,
    /// The heartbeat's store (`heartbeat.cc`), read without a lock or a write, for its addressing table: each persona's
    /// names and her stewarded projects' names. None addresses each by her own names.
    #[serde(default)]
    addressing: Option<PathBuf>,
    cast: Vec<CastEntry>,
    #[serde(default, rename = "message")]
    script: Vec<Message>,
}

fn one() -> usize {
    1
}

fn two() -> i64 {
    2
}

fn exchange_minutes() -> i64 {
    EXCHANGE_MINUTES
}

fn beat_s() -> u32 {
    DEFAULT_BEAT_S
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct CastEntry {
    id: String,
    name: String,
    /// Her persona state, relative to the plan; its `personaId` is her id's localpart.
    state: PathBuf,
    /// Her rooms; none is every room of the plan.
    #[serde(default)]
    rooms: Vec<String>,
    /// The rooms that are hers, where any human line wakes her. Neither the heartbeat's table nor
    /// `persona.env` records which rooms a Mind owns, so the plan says; a direct message is always hers.
    #[serde(default)]
    own_rooms: Vec<String>,
    /// What a read of her domain returns on every turn of hers (`[cast.domain]`, `domain::DomainFacts`), windowed from her
    /// last turn in the run; none leaves her packets without the section. No forge and no mind is read.
    #[serde(default)]
    domain: Option<DomainFacts>,
    /// Her recorded reads (`[[cast.read]]`, map 16.22.3): what each read she reaches for returns; none, and she cannot read.
    #[serde(default, rename = "read")]
    reads: Option<ReadFixture>,
}

/// Her reads in a simulation (map 16.25.8): a campaign of hers from her domain fixture, the one owner of what her
/// campaign holds, formatted as a live read formats rulings (`read::rulings_text`); every other read from her recorded
/// reads.
struct CastReads<'a> {
    recorded: &'a ReadFixture,
    domain: Option<&'a DomainFacts>,
}

impl ReadSource for CastReads<'_> {
    fn read(&self, request: &ReadRequest, since: DateTime<Utc>) -> Result<String, ReadFailure> {
        let ReadRequest::Campaign(slug) = request else { return self.recorded.read(request, since) };
        let campaign = self.domain.and_then(|facts| facts.campaigns.iter().find(|campaign| campaign.slug.eq_ignore_ascii_case(slug))).ok_or(ReadFailure::NotFound)?;
        let mut rulings: Vec<_> = campaign.rulings.iter().filter(|ruling| ruling.at >= since).collect();
        rulings.sort_by_key(|ruling| std::cmp::Reverse(ruling.at));
        read::rulings_text(rulings.into_iter().map(|ruling| (ruling.title.as_str(), ruling.ruling.as_deref())))
    }
}

#[derive(Clone)]
struct Member {
    entry: CastEntry,
    state: Value,
    addressee: Addressee,
    /// Where her addressee came from: the heartbeat's table, or her own names.
    names_from: &'static str,
    rooms: Vec<String>,
}

/// Per room, how many lines she had seen when a turn of hers last read it: a line at or past that is new to her.
type Seen = BTreeMap<String, usize>;

fn unseen(seen: &Seen, lines: &[Line], at: usize) -> bool {
    at >= seen.get(&lines[at].room).copied().unwrap_or(0)
}

/// One persona's view of the room at her turn: the lines she has not seen are new.
struct View<'a> {
    lines: &'a RefCell<Vec<Line>>,
    viewer: &'a str,
    rooms: &'a [String],
    seen: &'a Seen,
}

impl MouthReader for View<'_> {
    fn pending(&self) -> Result<ChatPending> {
        let lines = self.lines.borrow();
        Ok(pending_for(&lines, self.viewer, self.rooms, |at| unseen(self.seen, &lines, at)))
    }
}

struct Names<'a>(&'a [Addressee]);

impl HeartbeatView for Names<'_> {
    fn addressing(&self) -> Result<Option<Addressing>> {
        Ok(Some(Addressing { minds: self.0.to_vec() }))
    }
}

/// One Mind's state in one run: the copy the Interpreter's put changes, refusing a put under a stale `updatedAt` as the daemon does.
struct InRun(RefCell<Value>);

impl PersonaSource for InRun {
    fn persona(&self) -> Result<(Value, String)> {
        let state = self.0.borrow().clone();
        let receipt = state["updatedAt"].as_str().unwrap_or_default().to_owned();
        Ok((state, receipt))
    }
}

impl PersonaStore for InRun {
    fn put(&self, state: &Value, expected_updated_at: Option<&str>, _session: &str) -> Result<Put> {
        let mut held = self.0.borrow_mut();
        if expected_updated_at != held["updatedAt"].as_str() {
            return Ok(Put::Stale);
        }
        *held = state.clone();
        Ok(Put::Committed)
    }
}

/// What one Interpreter row did, as the report names it: the deltas by `family change`, her intentions it added, readied or
/// dropped with their words from her state after it, the identity fields it changed, and what the guards refused with why.
fn done(row: &Value, after: &Value) -> Value {
    let changes = || row["applied"].as_array().into_iter().flatten();
    let mut deltas: BTreeMap<String, usize> = BTreeMap::new();
    for change in changes() {
        *deltas.entry(format!("{} {}", change["family"].as_str().unwrap_or_default(), change["change"].as_str().unwrap_or_default())).or_insert(0) += 1;
    }
    let words = |id: &str| after["candidateActions"]["actions"].as_array().into_iter().flatten().find(|action| action["id"] == id).and_then(|action| action["summary"].as_str()).unwrap_or_default().to_owned();
    let intentions: Vec<Value> = changes().filter(|change| change["family"] == "intend").map(|change| json!({ "change": change["change"], "id": change["id"], "words": words(change["id"].as_str().unwrap_or_default()) })).collect();
    let identity: Vec<&Value> = changes().filter(|change| change["family"] == "self" && change["change"] == "identity").map(|change| &change["id"]).collect();
    let refused: Vec<String> = row["refused"].as_array().into_iter().flatten().map(|refusal| format!("{}: {}", refusal["family"].as_str().unwrap_or_default(), refusal["reason"].as_str().map_or_else(|| refusal["reason"].to_string(), str::to_owned))).collect();
    json!({ "status": row["status"], "error": row["error"], "deltas": deltas, "intentions": intentions, "identity": identity, "refused": refused })
}

fn speaker(line: &Line, member: &Member, operators: &[String], cast: &[String]) -> Speaker {
    if line.from == member.entry.id {
        Speaker::Her
    } else if operators.contains(&line.from) {
        Speaker::Operator
    } else if cast.contains(&line.from) {
        Speaker::Mind
    } else {
        Speaker::Member
    }
}

/// How a Mind's line addressed her, by the evidence `is_for` had, strongest first: a Matrix tag or a reply to her, her
/// Matrix id written as plain text, or one of her names in the text.
fn how_addressed(line: &Line, at: usize, member: &Member, lines: &[Line]) -> &'static str {
    let delivery = line.delivery(at, &member.entry.id, lines);
    if delivery.mentions.contains(&member.entry.id) || delivery.basis.is_some() {
        "mention or reply"
    } else if line.says.to_lowercase().contains(&member.entry.id.to_lowercase()) {
        "id as text"
    } else {
        "name in text"
    }
}

/// One wake: why (the strongest cause among her new lines) and, when only Minds' lines caused
/// it, the strongest evidence that addressed her and the lines that did.
struct Woken {
    cause: WakeCause,
    /// The newest line with that cause: its room is the turn's room.
    line: usize,
    how: Option<&'static str>,
    by: Vec<Value>,
}

/// The lines she sees, and their facts from the heartbeat's one owner of them.
fn seeing(lines: &[Line], member: &Member, cast: &[String], gap: Duration) -> (Vec<usize>, Vec<LineFacts>) {
    let visible: Vec<usize> = (0..lines.len()).filter(|at| lines[*at].visible_to(&member.entry.id, &member.rooms)).collect();
    let facts: Vec<FactLine> = visible.iter().map(|at| FactLine { sender: &lines[*at].from, room: &lines[*at].room, at_ms: lines[*at].at_ms }).collect();
    let facts = line_facts(&facts, &member.entry.id, cast, &member.entry.own_rooms, u64::try_from(gap.num_milliseconds()).unwrap_or(0));
    (visible, facts)
}

/// Her wake, if a line she has not seen wakes her: in the room of the earliest such line, with the strongest cause among
/// that room's waking lines.
fn woken(lines: &[Line], seen: &Seen, member: &Member, operators: &[String], cast: &[String], visible: Vec<usize>, facts: Vec<LineFacts>) -> Option<Woken> {
    let mut found: Vec<(usize, WakeCause)> = Vec::new();
    for (at, facts) in visible.into_iter().zip(facts) {
        if !unseen(seen, lines, at) {
            continue;
        }
        let delivery = lines[at].delivery(at, &member.entry.id, lines);
        if let Some(cause) = wakes(&member.addressee, &delivery, speaker(&lines[at], member, operators, cast), facts) {
            found.push((at, cause));
        }
    }
    let room = &lines[found.first()?.0].room;
    found.retain(|(at, _)| lines[*at].room == *room);
    let cause = found.iter().map(|(_, cause)| *cause).min()?;
    let line = found.iter().rev().find(|(_, found)| *found == cause).map_or(0, |(at, _)| *at);
    if cause != WakeCause::AddressedByMind {
        return Some(Woken { cause, line, how: None, by: vec![] });
    }
    let addressing: Vec<usize> = found.iter().filter(|(_, cause)| *cause == WakeCause::AddressedByMind).map(|(at, _)| *at).collect();
    let rank = |how: &str| ["mention or reply", "id as text", "name in text"].iter().position(|one| *one == how).unwrap_or(3);
    let how = addressing.iter().map(|at| how_addressed(&lines[*at], *at, member, lines)).min_by_key(|how| rank(how));
    let by = addressing.iter().map(|at| json!({ "from": lines[*at].from, "how": how_addressed(&lines[*at], *at, member, lines), "says": lines[*at].says })).collect();
    Some(Woken { cause, line, how, by })
}

/// The wire spelling of a cause, and of the beat.
fn cause_word(cause: Option<WakeCause>) -> &'static str {
    match cause {
        Some(WakeCause::AddressedByHuman) => "addressed_by_human",
        Some(WakeCause::Human) => "human",
        Some(WakeCause::AddressedByMind) => "addressed_by_mind",
        None => "beat",
    }
}

/// A seeded shuffle, so the order of those woken together is drawn, and replays.
fn shuffled<T>(mut items: Vec<T>, seed: u64) -> Vec<T> {
    let mut draw = Draw(seed);
    for at in (1..items.len()).rev() {
        let pick = (draw.next() % (at as u64 + 1)) as usize;
        items.swap(at, pick);
    }
    items
}

/// Runs the plan: every repeat one simulation, all of them in one Markdown report.
pub fn simulate(harness: &Harness, plan_path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(plan_path).with_context(|| format!("the plan {} could not be read", plan_path.display()))?;
    let plan: SimFile = toml::from_str(&text).with_context(|| format!("the plan {} is not a simulation plan", plan_path.display()))?;
    if plan.cast.is_empty() || plan.cast.len() > CAST_MAX {
        bail!("a simulation holds 1 to {CAST_MAX} personas, not {}", plan.cast.len());
    }
    if plan.rounds == 0 || plan.repeats == 0 || plan.rooms.is_empty() || plan.round_minutes <= 0 {
        bail!("a simulation needs rounds, repeats, a room and a positive round_minutes");
    }
    let base = plan_path.parent().unwrap_or(Path::new("."));
    let members = cast_of(&plan, base)?;
    let group_state = tuning::load(&harness.tuning).map(|loaded| loaded.tuning.select.group_state).ok();
    let runs: Vec<Value> = (0..plan.repeats).map(|repeat| run(harness, &plan, &members, repeat)).collect::<Result<_>>()?;
    Ok(markdown(plan_path, &plan, &members, group_state, &runs))
}

/// The plan's cast: each persona's state, checked as a put would check it, and her addressee, from the heartbeat's
/// table when the plan names it and the table holds her; and the script checked against the rooms.
fn cast_of(plan: &SimFile, base: &Path) -> Result<Vec<Member>> {
    let table = match &plan.addressing {
        Some(path) => FileStore::new(base.join(path)).addressing().with_context(|| format!("the heartbeat store {} could not be read", path.display()))?.unwrap_or_default(),
        None => Addressing::default(),
    };
    let mut members = Vec::new();
    for entry in &plan.cast {
        // One fixture owns what her campaign holds (map 16.25.8): her `[cast.domain]`, never a recorded read.
        if entry.reads.as_ref().is_some_and(|reads| reads.records("campaign")) {
            bail!("{}'s [[cast.read]] records a campaign read: what her campaign holds is her [cast.domain]'s campaigns, with each ruling's `ruling` text", entry.name);
        }
        let state = state_file(&base.join(&entry.state), localpart(&entry.id))?;
        let rooms = if entry.rooms.is_empty() { plan.rooms.clone() } else { entry.rooms.clone() };
        let (addressee, names_from) = match table.minds.iter().find(|row| row.matrix_id() == entry.id) {
            Some(row) => (row.clone(), "the heartbeat's table"),
            None => {
                let public = state["publicName"].as_str().unwrap_or_default().to_owned();
                let names = [localpart(&entry.id), entry.name.as_str(), public.as_str()].into_iter().filter(|name| !name.is_empty()).map(str::to_owned).collect::<Vec<_>>();
                (Addressee::new(&entry.id, names.iter().map(String::as_str)), "her own names")
            }
        };
        members.push(Member { addressee, names_from, entry: entry.clone(), state, rooms });
    }
    for (at, message) in plan.script.iter().enumerate() {
        if message.ago.is_some() || message.new || message.tag {
            bail!("script message {} uses a room fixture's ago, new or tag: a script names its round and its mentions", at + 1);
        }
        if !message.dm && !plan.rooms.contains(&message.room) {
            bail!("script message {} is in {}, which is not one of the rooms", at + 1, message.room);
        }
        if message.dm && message.to.as_ref().is_none_or(|to| !plan.cast.iter().any(|entry| entry.id == *to)) {
            bail!("script message {} is a direct message: name its recipient, a cast member, in `to`", at + 1);
        }
        if message.dm && plan.rooms.contains(&message.room) {
            bail!("script message {} is a direct message in {}, one of the plan's rooms: a direct message has its own room", at + 1, message.room);
        }
    }
    Ok(members)
}

fn run(harness: &Harness, plan: &SimFile, members: &[Member], repeat: usize) -> Result<Value> {
    let seed = plan.seed.wrapping_add(repeat as u64);
    let cast: Vec<String> = members.iter().map(|member| member.entry.id.clone()).collect();
    let addressees: Vec<Addressee> = members.iter().map(|member| member.addressee.clone()).collect();
    // Each Mind's state as this run moves it: the one the wake reads and the Interpreter's put changes.
    let held: Vec<InRun> = members.iter().map(|member| InRun(RefCell::new(member.state.clone()))).collect();
    let interpreter = match harness.model {
        Some(model) => Some((model, tuning::load(&harness.tuning)?.tuning.interpreter.model)),
        None => None,
    };
    let at_round = |round: usize| plan.start + Duration::minutes(plan.round_minutes * round as i64);
    let mut lines: Vec<Line> = Vec::new();
    // Per line: the round, and the cause of the turn that spoke it (none for a script line).
    let mut rounds_of: Vec<usize> = Vec::new();
    let mut causes: Vec<Option<&'static str>> = Vec::new();
    let scripted = |round: usize, lines: &mut Vec<Line>, rounds_of: &mut Vec<usize>, causes: &mut Vec<Option<&'static str>>| -> Result<()> {
        for (at, message) in plan.script.iter().enumerate().filter(|(_, message)| message.round.unwrap_or(0) == round) {
            lines.push(Line::of(message, at_round(round) + Duration::seconds(at as i64), None, at)?);
            rounds_of.push(round);
            causes.push(None);
        }
        Ok(())
    };
    scripted(0, &mut lines, &mut rounds_of, &mut causes)?;
    let opening = lines.len();
    let mut seen: Vec<Seen> = vec![Seen::new(); members.len()];
    let mut last_beat = plan.start;
    // The lines whose open floor a Mind took, so no other is picked for them.
    let mut floor_taken: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    // Every turn record of hers, oldest first: the run's trace, which her last outcome, her recent selections, her exchange
    // and her last wake are read from (`turn::history`).
    let mut records: Vec<Vec<Value>> = vec![Vec::new(); members.len()];
    let mut turns = Vec::new();
    let mut counter = 0u64;
    for round in 1..=plan.rounds {
        scripted(round, &mut lines, &mut rounds_of, &mut causes)?;
        let round_at = at_round(round);
        // Decided from the room as the round opens, as a poll decides from the pending it read.
        let mut seeings: Vec<(Vec<usize>, Vec<LineFacts>)> = members.iter().map(|member| seeing(&lines, member, &cast, Duration::minutes(plan.exchange_minutes))).collect();
        // The open floor, as the heartbeat judges it: each line some Mind has not seen and no Mind has taken falls to one
        // Mind, the beat's pick among those who hear it.
        let standing = |at: usize, member: &Member| Standing {
            slug: localpart(&member.entry.id).to_owned(),
            eligible: true,
            waited_s: last_wake(&records[at]).map(|turn| u64::try_from((round_at - turn).num_seconds()).unwrap_or(0)),
            last_turn_ms: last_wake(&records[at]).map(|turn| turn.timestamp_millis()),
            topic_permille: 0,
            addressed_by_member: addressed_by_member(&plan.operators, &member.addressee, &pending_for(&lines, &member.entry.id, &member.rooms, |index| unseen(&seen[at], &lines, index)).deliveries),
        };
        let standings: Vec<Standing> = members.iter().enumerate().map(|(at, member)| standing(at, member)).collect();
        let mut won: Vec<Vec<usize>> = vec![Vec::new(); members.len()];
        for line in 0..lines.len() {
            if floor_taken.contains(&line) {
                continue;
            }
            let hearers: Vec<(usize, Hearer)> = members
                .iter()
                .enumerate()
                .filter(|(at, _)| unseen(&seen[*at], &lines, line))
                .filter_map(|(at, member)| {
                    let place = seeings[at].0.iter().position(|visible| *visible == line)?;
                    Some((at, Hearer { addressee: &member.addressee, delivery: lines[line].delivery(line, &member.entry.id, &lines), open: seeings[at].1[place].open_floor, standing: standings[at].clone() }))
                })
                .collect();
            let Some(first) = hearers.first().map(|(at, _)| *at) else { continue };
            let hearing: Vec<Hearer> = hearers.iter().map(|(_, hearer)| Hearer { addressee: hearer.addressee, delivery: hearer.delivery.clone(), open: hearer.open, standing: hearer.standing.clone() }).collect();
            if let Some(winner) = floor_to(&hearing, speaker(&lines[line], &members[first], &plan.operators, &cast), plan.beat_s) {
                won[hearers[winner].0].push(line);
                floor_taken.insert(line);
            }
        }
        for (at, (visible, facts)) in seeings.iter_mut().enumerate() {
            for (line, facts) in visible.iter().zip(facts.iter_mut()) {
                facts.open_floor &= won[at].contains(line);
            }
        }
        let mut woke: Vec<(usize, Option<Woken>)> = members
            .iter()
            .zip(seeings)
            .enumerate()
            .filter_map(|(at, (member, (visible, facts)))| woken(&lines, &seen[at], member, &plan.operators, &cast, visible, facts).map(|why| (at, Some(why))))
            .collect();
        // The beat, as the heartbeat's: when it has fallen, one more wake for the winner of `tempo::pick` among those
        // not already woken.
        if plan.beat_s > 0 && (round_at - last_beat).num_seconds() >= i64::from(plan.beat_s) {
            let standings: Vec<Standing> = members
                .iter()
                .enumerate()
                .map(|(at, member)| Standing {
                    slug: localpart(&member.entry.id).to_owned(),
                    eligible: !woke.iter().any(|(woken, _)| *woken == at),
                    waited_s: last_wake(&records[at]).map(|turn| u64::try_from((round_at - turn).num_seconds()).unwrap_or(0)),
                    last_turn_ms: last_wake(&records[at]).map(|turn| turn.timestamp_millis()),
                    topic_permille: 0,
                    addressed_by_member: addressed_by_member(&plan.operators, &member.addressee, &pending_for(&lines, &member.entry.id, &member.rooms, |index| unseen(&seen[at], &lines, index)).deliveries),
                })
                .collect();
            if let Some(winner) = pick(&standings, plan.beat_s) {
                woke.push((winner, None));
                last_beat = round_at;
            }
        }
        for (at, why) in shuffled(woke, seed ^ (round as u64).wrapping_mul(0x9E37_79B9)) {
            counter += 1;
            let member = &members[at];
            let id = member.entry.id.clone();
            let fresh: Vec<&Line> = lines.iter().enumerate().filter(|(index, line)| unseen(&seen[at], &lines, *index) && line.from != id && line.visible_to(&id, &member.rooms)).map(|(_, line)| line).collect();
            // The turn is in the room of the line that woke her; a beat's, in the room of the newest line she has not seen.
            let woke_on = why.as_ref().map(|why| &lines[why.line]).or(fresh.last().copied());
            let here = woke_on.map_or_else(|| member.rooms[0].clone(), |line| line.room.clone());
            let kind = if fresh.iter().any(|line| line.room == here) { TurnKind::Chat } else { TurnKind::Beat };
            let now = round_at + Duration::seconds(30 + counter as i64);
            let past = history(&records[at]);
            let request = Request {
                instance: localpart(&id).to_owned(),
                kind,
                state: Some(held[at].0.borrow().clone()),
                rooms: vec![here.clone()],
                seed: seed.wrapping_mul(1_000_003).wrapping_add(counter),
                renders: Some(1),
                judge_against: None,
                operators: plan.operators.clone(),
                minds: cast.clone(),
                own_sender: id.clone(),
                tuning: harness.tuning.clone(),
                through: Through::Persona,
                last_heard: vec![],
                recent: past.recent,
                own_rooms: member.entry.own_rooms.clone(),
                woken_for: claimed(why.as_ref().map(|why| lines[why.line].delivery(why.line, &id, &lines).event_id).as_deref(), &won[at].iter().map(|line| lines[*line].delivery(*line, &id, &lines).event_id).collect::<Vec<_>>()),
                told: past.told,
                tools: vec![],
                last_wake: past.last_wake,
                records: past.records,
            };
            // What the room held when she read it, before her own lines go in.
            let read_to = lines.len();
            let key = format!("r{}-t{counter}", repeat + 1);
            let room = RefCell::new(std::mem::take(&mut lines));
            let waked = {
                let view = View { lines: &room, viewer: &id, rooms: &member.rooms, seen: &seen[at] };
                let names = Names(&addressees);
                let reads = member.entry.reads.as_ref().map(|recorded| CastReads { recorded, domain: member.entry.domain.as_ref() });
                let organs = Organs { persona: None, chat: Some(&view), addressing: Some(&names), model: harness.model, domain: member.entry.domain.as_ref().map(|facts| facts as &dyn DomainSource), reads: reads.as_ref().map(|reads| reads as &dyn ReadSource) };
                wake(&organs, &request, now)?
            };
            lines = room.into_inner();
            let cause = cause_word(why.as_ref().map(|why| why.cause));
            rounds_of.resize(lines.len(), round);
            causes.resize(lines.len(), Some(cause));
            let failed = waked.failed.as_ref().map(|fault| fault.reason.clone());
            // A line is seen by her only through a wake whose record carries a decision (K65, map 16.34.3): a failed wake
            // sees nothing, so its lines wake her again and show again, as the live mouth hands out a delivery until it is
            // acked. Only the room she read is seen. A later step that broke (`broke_after`) still sees: a decision stands.
            if failed.is_none() {
                seen[at].insert(here.clone(), read_to);
            }
            // Nothing speaks in a wake (the agent does), so a wake that did not fail is silent.
            let line: Option<String> = None;
            let outcome = if failed.is_some() { "failed" } else { "silent" };
            let (how, by) = why.map_or((None, vec![]), |why| (why.how, why.by));
            let mut turn = json!({ "round": round, "persona": member.entry.name, "id": id, "woke": cause, "how": how, "addressed_by": by, "kind": kind, "room": here, "outcome": outcome, "failed": failed, "said": line, "report": waked.report });
            let seq = records[at].len();
            records[at].push(json!({ "key": key, "seq": seq, "room": here, "rooms": [here], "held": [], "narration": waked.narration, "prose": waked.prose, "usage": waked.usage, "selected": waked.report["renders"][0]["selected"], "status": if failed.is_none() { "completed" } else { "failed" }, "failed": failed, "at": now.to_rfc3339() }));
            // The Interpreter, as the drain takes it after a completed wake: the same call and put (`interpret_and_put`) against her
            // in-run copy, its receipt a row of her trace that her next wake is told from (`outcome::told`).
            if failed.is_none()
                && let (Some((model, model_name)), Some(narration), Some(prose)) = (interpreter.as_ref(), waked.narration.as_deref(), waked.prose.as_deref())
            {
                let before = held[at].0.borrow().clone();
                let heard = heard_of(&before, &waked.report["packet"], &here, [], &plan.operators, &cast, true, None, narration, prose);
                // A call id the connector has not seen: the plan's clock repeats from run to run, so the call takes the wall clock, as `wake_id` does.
                let made = interpret_and_put(*model, model_name, &format!("{key}-i{}", Utc::now().timestamp_nanos_opt().unwrap_or_default()), &held[at], &Slug(localpart(&id).to_owned()), &before, &heard, narration, prose, &key, now, &|| now, &|_| Ok(()));
                let mut row = made.row;
                row["seq"] = json!(records[at].len());
                row["at"] = json!(now.to_rfc3339());
                row["wake"] = json!(key);
                turn["did"] = done(&row, &held[at].0.borrow());
                turn["interpreter"] = row.clone();
                records[at].push(row);
            }
            turns.push(turn);
        }
    }
    // The cast as the run ended: each Mind with the state its Interpreter left her.
    let ended: Vec<Member> = members.iter().zip(&held).map(|(member, held)| Member { state: held.0.borrow().clone(), ..member.clone() }).collect();
    let metrics = metrics(&ended, &lines, &rounds_of, &causes, opening, &turns, plan.rounds);
    let transcript: Vec<Value> = lines.iter().zip(&rounds_of).zip(&causes).map(|((line, round), cause)| json!({ "round": round, "room": line.room, "from": line.from, "name": line.name, "says": line.says, "mind": cast.contains(&line.from), "woke": cause })).collect();
    Ok(json!({ "repeat": repeat + 1, "seed": seed, "transcript": transcript, "turns": turns, "metrics": metrics }))
}

/// Words that mark talk about the work. A cheap lexical heuristic for the work-talk share, not a classifier: it counts
/// a line as work talk when any of these appears as a word in it.
const WORK_WORDS: [&str; 26] = [
    "repo", "repos", "pr", "commit", "merge", "deploy", "build", "test", "tests", "bug", "branch", "code", "release", "issue", "pipeline", "crate", "schema", "spec", "cargo", "clippy", "daemon", "patch", "refactor", "migration", "server", "ticket",
];

fn work_talk(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).any(|word| WORK_WORDS.contains(&word.to_lowercase().as_str()))
}

/// Mean pairwise cosine between the speakers' texts; speakers with no text are left out.
fn mean_pairwise(texts: &BTreeMap<String, String>) -> Option<f64> {
    let spoken: Vec<&String> = texts.values().filter(|text| !text.trim().is_empty()).collect();
    let mut sum = 0.0;
    let mut pairs = 0usize;
    for (at, a) in spoken.iter().enumerate() {
        for b in &spoken[at + 1..] {
            sum += cosine(a, b);
            pairs += 1;
        }
    }
    (pairs > 0).then(|| sum / pairs as f64)
}

/// Which rounds a measure keeps.
type Keep<'a> = &'a dyn Fn(usize) -> bool;

/// A Mind-to-Mind reply: a Mind's line spoken in a turn another Mind's line woke.
fn mind_reply(cause: Option<&str>) -> bool {
    matches!(cause, Some("addressed_by_mind" | "mind"))
}

/// Per room: Mind-to-Mind replies in a row with no human line and no human-woken answer between them.
fn reply_chains(lines: &[Line], causes: &[Option<&str>], opening: usize, cast: &[&str]) -> Value {
    let mut rooms: BTreeMap<String, (usize, usize, usize, usize)> = BTreeMap::new();
    for (line, cause) in lines.iter().zip(causes).skip(opening) {
        let (longest, chains, total, run) = rooms.entry(line.room.clone()).or_default();
        if cast.contains(&line.from.as_str()) && mind_reply(*cause) {
            *run += 1;
            *total += 1;
            *longest = (*longest).max(*run);
        } else {
            *chains += usize::from(*run >= 3);
            *run = 0;
        }
    }
    let out: BTreeMap<String, Value> = rooms
        .into_iter()
        .map(|(room, (longest, chains, total, run))| (room, json!({ "longest": longest, "chains_of_3_or_more": chains + usize::from(run >= 3), "mind_to_mind_replies": total })))
        .collect();
    json!(out)
}

fn metrics(members: &[Member], lines: &[Line], rounds_of: &[usize], causes: &[Option<&str>], opening: usize, turns: &[Value], rounds: usize) -> Value {
    let cast: Vec<&str> = members.iter().map(|member| member.entry.id.as_str()).collect();
    let outcome = |turn: &&Value, what: &str| turn["outcome"] == what;
    let mut per = BTreeMap::new();
    for member in members {
        let mine: Vec<&Value> = turns.iter().filter(|turn| turn["id"] == member.entry.id.as_str()).collect();
        let (spoke, silent, failed) = (mine.iter().filter(|turn| outcome(turn, "spoke")).count(), mine.iter().filter(|turn| outcome(turn, "silent")).count(), mine.iter().filter(|turn| outcome(turn, "failed")).count());
        let mut addressed = BTreeMap::new();
        for (at, line) in lines.iter().enumerate().skip(opening).filter(|(_, line)| line.from == member.entry.id) {
            for other in members.iter().filter(|other| other.entry.id != member.entry.id) {
                if is_for(&other.addressee, &line.delivery(at, &other.entry.id, lines)) {
                    *addressed.entry(other.entry.name.clone()).or_insert(0u64) += 1;
                }
            }
        }
        let answered = spoke + silent;
        // What the Interpreter did to her over the run: its calls and the ones that kept nothing, the deltas by `family change`,
        // her intentions added and readied, her identity changes, the items the guards refused, and her short-term size at the end.
        let interpreted: Vec<&Value> = mine.iter().map(|turn| &turn["did"]).filter(|did| did.is_object()).collect();
        let mut deltas: BTreeMap<&str, u64> = BTreeMap::new();
        for did in &interpreted {
            for (what, count) in did["deltas"].as_object().into_iter().flatten() {
                *deltas.entry(what.as_str()).or_insert(0) += count.as_u64().unwrap_or(0);
            }
        }
        let intentions = |change: &str| interpreted.iter().flat_map(|did| did["intentions"].as_array().into_iter().flatten()).filter(|intention| intention["change"] == change).count();
        let interpreter = json!({
            "calls": mine.iter().filter(|turn| turn["interpreter"].is_object()).count(),
            "kept_nothing": interpreted.iter().filter(|did| did["status"] != "ok").count(),
            "deltas": deltas,
            "intentions_added": intentions("added"),
            "intentions_ready": intentions("ready"),
            "identity_changes": interpreted.iter().map(|did| did["identity"].as_array().map_or(0, Vec::len)).sum::<usize>(),
            "refused": interpreted.iter().map(|did| did["refused"].as_array().map_or(0, Vec::len)).sum::<usize>(),
            "short_term_at_end": member.state["thoughtMemory"]["shortTerm"].as_array().map_or(0, Vec::len),
        });
        per.insert(member.entry.name.clone(), json!({ "turns": mine.len(), "messages": spoke, "failed": failed, "silence_rate": if answered == 0 { Value::Null } else { json!(silent as f64 / answered as f64) }, "addressed": addressed, "interpreter": interpreter }));
    }
    let half = rounds.div_ceil(2);
    let spoken_by = |keep: Keep| -> BTreeMap<String, String> {
        let mut texts = BTreeMap::new();
        for (line, _) in lines.iter().zip(rounds_of).skip(opening).filter(|(line, round)| cast.contains(&line.from.as_str()) && keep(**round)) {
            let text: &mut String = texts.entry(line.from.clone()).or_default();
            text.push(' ');
            text.push_str(&line.says);
        }
        texts
    };
    let prose_by = |keep: Keep| -> BTreeMap<String, String> {
        let mut texts = BTreeMap::new();
        for turn in turns.iter().filter(|turn| turn["round"].as_u64().is_some_and(|round| keep(round as usize))) {
            let text: &mut String = texts.entry(turn["id"].as_str().unwrap_or_default().to_owned()).or_default();
            text.push(' ');
            text.push_str(turn["report"]["renders"][0]["persona"]["prose"].as_str().unwrap_or_default());
        }
        texts
    };
    let (all, early, late): (Keep, Keep, Keep) = (&|_| true, &|round| round <= half, &|round| round > half);
    let mind_lines: Vec<&Line> = lines[opening..].iter().filter(|line| cast.contains(&line.from.as_str())).collect();
    const CAUSES: [&str; 5] = ["addressed_by_human", "human", "addressed_by_mind", "mind", "beat"];
    let count_causes = |these: &[&Value]| -> BTreeMap<&str, usize> { CAUSES.iter().map(|cause| (*cause, these.iter().filter(|turn| turn["woke"] == *cause).count())).collect() };
    let wakes_by_round: Vec<Value> = (1..=rounds)
        .map(|round| {
            let these: Vec<&Value> = turns.iter().filter(|turn| turn["round"] == round).collect();
            json!({ "round": round, "causes": count_causes(&these) })
        })
        .collect();
    let every: Vec<&Value> = turns.iter().collect();
    let mind_woken: Vec<&Value> = turns.iter().filter(|turn| turn["woke"] == "addressed_by_mind").collect();
    let by_how = |how: &str| mind_woken.iter().filter(|turn| turn["how"] == how).count();
    let id_as_text: Vec<Value> = mind_woken.iter().filter(|turn| turn["how"] == "id as text").map(|turn| json!({ "round": turn["round"], "persona": turn["persona"], "by": turn["addressed_by"] })).collect();
    let (silent, failed) = (turns.iter().filter(|turn| turn["outcome"] == "silent").count(), turns.iter().filter(|turn| turn["outcome"] == "failed").count());
    let answered = turns.len() - failed;
    let work = mind_lines.iter().filter(|line| work_talk(&line.says)).count();
    let overlaps: Vec<f64> = turns.iter().filter_map(|turn| turn["report"]["renders"][0]["heard_overlap"].as_f64()).collect();
    let narration = json!({
        "mean_heard_overlap": if overlaps.is_empty() { Value::Null } else { json!(overlaps.iter().sum::<f64>() / overlaps.len() as f64) },
        "high_overlap": overlaps.iter().filter(|overlap| **overlap > OVERLAP_FLAG).count(),
        "offers_options": turns.iter().filter(|turn| turn["report"]["renders"][0]["offers_options"] == true).count(),
        "narrations": overlaps.len(),
    });
    // Every Interpreter call of every wake, by its output (K66, map 16.34.4): how many came within a quarter of the cap.
    let interpreter_calls: Vec<u64> = turns.iter().filter(|turn| turn["interpreter"].is_object()).map(|turn| turn["interpreter"]["usage"]["output_tokens"].as_u64().unwrap_or(0)).collect();
    let near_cap = interpreter_calls.iter().filter(|out| **out * 4 > u64::from(MAX_OUTPUT_TOKENS) * 3).count();
    json!({
        "interpreter_calls": { "calls": interpreter_calls.len(), "over_three_quarters_of_cap": near_cap, "cap": MAX_OUTPUT_TOKENS },
        "narration": narration,
        "personas": per,
        "turns": turns.len(),
        "wakes": count_causes(&every),
        "failed": failed,
        "mind_messages": mind_lines.len(),
        "silence_rate": if answered == 0 { Value::Null } else { json!(silent as f64 / answered as f64) },
        "reply_chains": reply_chains(lines, causes, opening, &cast),
        "convergence_lines": { "all": mean_pairwise(&spoken_by(all)), "first_half": mean_pairwise(&spoken_by(early)), "second_half": mean_pairwise(&spoken_by(late)) },
        "convergence_prose": { "all": mean_pairwise(&prose_by(all)), "first_half": mean_pairwise(&prose_by(early)), "second_half": mean_pairwise(&prose_by(late)) },
        "work_talk_share": if mind_lines.is_empty() { Value::Null } else { json!(work as f64 / mind_lines.len() as f64) },
        "wakes_by_round": wakes_by_round,
        "mind_addressed_wakes": { "total": mind_woken.len(), "mention_or_reply": by_how("mention or reply"), "id_as_text": by_how("id as text"), "name_in_text": by_how("name in text"), "id_as_text_wakes": id_as_text },
    })
}

/// A line's text on one Markdown line: its paragraph breaks shown as ` / `.
fn one_line(text: &str) -> String {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" / ")
}

fn number(value: &Value) -> String {
    value.as_f64().map_or_else(|| "n/a".into(), |number| format!("{number:.3}"))
}

/// `count` lines spread evenly over the transcript, the first and the last included.
fn representative(transcript: &[Value], count: usize) -> Vec<&Value> {
    if transcript.len() <= count {
        return transcript.iter().collect();
    }
    let mut at: Vec<usize> = (0..count).map(|index| index * (transcript.len() - 1) / (count - 1)).collect();
    at.dedup();
    at.into_iter().map(|index| &transcript[index]).collect()
}

fn transcript_line(line: &Value) -> String {
    let who = if line["mind"] == true { line["name"].as_str().unwrap_or_default().to_owned() } else { format!("{} (human)", line["name"].as_str().unwrap_or_default()) };
    let woke = line["woke"].as_str().map_or_else(String::new, |cause| format!(" _(woke: {cause})_"));
    format!("- r{} {} **{who}**{woke}: {}", line["round"], line["room"].as_str().unwrap_or_default(), one_line(line["says"].as_str().unwrap_or_default()))
}

/// What the Interpreter did after one wake, in words: the deltas by family, the intentions added or readied with their words,
/// the identity fields changed and what the guards refused with why. Nothing when no Interpreter ran.
fn interpreter_words(did: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(error) = did["error"].as_str() {
        out.push(format!("kept nothing: {}", one_line(error)));
    }
    let deltas: Vec<String> = did["deltas"].as_object().into_iter().flatten().map(|(what, count)| format!("{what} x{count}")).collect();
    out.push(format!("deltas: {}", if deltas.is_empty() { "none".to_owned() } else { deltas.join(", ") }));
    for intention in did["intentions"].as_array().into_iter().flatten() {
        out.push(format!("intention {} (`{}`): {}", intention["change"].as_str().unwrap_or_default(), intention["id"].as_str().unwrap_or_default(), one_line(intention["words"].as_str().unwrap_or_default())));
    }
    for field in did["identity"].as_array().into_iter().flatten() {
        out.push(format!("identity changed: {}", field.as_str().unwrap_or_default()));
    }
    for refusal in did["refused"].as_array().into_iter().flatten() {
        out.push(format!("guard refused {}", refusal.as_str().unwrap_or_default()));
    }
    out
}

/// The packet's flags, as the report shows them (Soul's R5): the window her domain view shows and what it left out, the
/// context guards that bound, and what was clipped.
fn flags_markdown(out: &mut String, turn: &Value) {
    let packet = &turn["report"]["packet"];
    let list = |value: &Value| value.as_array().map(|items| items.iter().map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_owned)).collect::<Vec<_>>().join(", ")).filter(|text| !text.is_empty()).unwrap_or_else(|| "none".to_owned());
    let shown = &packet["domain_shown"];
    let domain = match (shown["since"].as_str(), shown["omitted"].as_str()) {
        (_, Some(why)) => format!("left out ({why})"),
        (Some(since), None) => format!("since {since}, {} older items left out", shown["left_out"]),
        (None, None) => "none".to_owned(),
    };
    let _ = writeln!(
        out,
        "Packet flags: domain view: {domain}; guards bound: {}; clipped: {}\n",
        list(&packet["bound"]),
        list(&packet["clipped"]),
    );
}

fn markdown(plan_path: &Path, plan: &SimFile, members: &[Member], group_state: Option<bool>, runs: &[Value]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Swarm simulation\n");
    let _ = writeln!(out, "> **What came of her last turn opens her next packet.** Each persona's turn record and the Interpreter's receipt row are carried to her next turn, as her trace carries them live; a turn's details show what she was told of it.
");
    let _ = writeln!(out, "- plan: `{}`", plan_path.display());
    let _ = writeln!(out, "- cast: {}", members.iter().map(|member| format!("{} (`{}`, `{}`, names from {})", member.entry.name, member.entry.id, member.entry.state.display(), member.names_from)).collect::<Vec<_>>().join(", "));
    let _ = writeln!(out, "- rooms: {}; rounds: {}; repeats: {}; seed: {}; minutes a round: {}; she is in a room's exchange when she spoke there within {} min", plan.rooms.join(", "), plan.rounds, plan.repeats, plan.seed, plan.round_minutes, plan.exchange_minutes);
    let owners: Vec<String> = members.iter().filter(|member| !member.entry.own_rooms.is_empty()).map(|member| format!("{}: {}", member.entry.name, member.entry.own_rooms.join(", "))).collect();
    let _ = writeln!(out, "- own rooms (from the plan: neither the heartbeat's table nor `persona.env` records room ownership): {}", if owners.is_empty() { "none".to_owned() } else { owners.join("; ") });
    let _ = writeln!(out, "- wake: humans pace (`heartbeat::wakes`); beat: {}", if plan.beat_s == 0 { "off".to_owned() } else { format!("every {} s of simulated time, one Persona by `tempo::pick`", plan.beat_s) });
    let _ = writeln!(out, "- group state in the Projector's packet: {}", match group_state { Some(true) => "on", Some(false) => "off", None => "unknown (the tuning did not load)" });
    let _ = writeln!(out, "- the Interpreter runs after each wake that did not fail, the drain's call and put (`interpret_and_put`) against each Mind's in-run copy of her state, with the review room taken as named: its deltas move her state for the run's later wakes; nothing speaks in a wake, so the room holds the script's lines only");
    let _ = writeln!(out, "- wakes are counted per wake, by its strongest cause: addressed by a human, a human line, addressed by a Mind, a Mind's line (control only), the beat. A Mind-addressed wake's evidence is its strongest: a Matrix mention or reply, her id written as text, a name in the text");
    let _ = writeln!(out, "- silence rate is per woken turn that did not fail; a failed call is counted apart. Reply chains are per room: Mind lines spoken in turns another Mind's line woke, in a row");
    let _ = writeln!(out, "- convergence is the mean pairwise cosine of speakers' word counts (lexical, cheap); work-talk share is a lexical heuristic over a fixed word list, not a classifier");
    let _ = writeln!(out, "- nothing is posted and no stored state is put; the model is asked twice a wake (the Projector and the Persona) and once more for the Interpreter
");
    for run in runs {
        let metrics = &run["metrics"];
        let wakes = &metrics["wakes"];
        let _ = writeln!(out, "## Repeat {} (seed {})\n", run["repeat"], run["seed"]);
        let _ = writeln!(out, "### Metrics\n");
        let _ = writeln!(
            out,
            "- wakes: {} (addressed by a human {}, a human line {}, addressed by a Mind {}, a Mind's line {}, the beat {}); failed {}",
            metrics["turns"], wakes["addressed_by_human"], wakes["human"], wakes["addressed_by_mind"], wakes["mind"], wakes["beat"], metrics["failed"]
        );
        let _ = writeln!(out, "- Mind messages: {}; silence rate per woken turn: {}", metrics["mind_messages"], number(&metrics["silence_rate"]));
        let calls = &metrics["interpreter_calls"];
        let _ = writeln!(out, "- Interpreter calls: {}; over 75% of the cap ({} output tokens): {}", calls["calls"], calls["cap"], calls["over_three_quarters_of_cap"]);
        if let Some(rooms) = metrics["reply_chains"].as_object() {
            for (room, chain) in rooms {
                let _ = writeln!(out, "- reply chains in {room}: longest {}, chains of 3 or more {}, Mind-to-Mind replies {}", chain["longest"], chain["chains_of_3_or_more"], chain["mind_to_mind_replies"]);
            }
        }
        let addressed = &metrics["mind_addressed_wakes"];
        let _ = writeln!(out, "- Mind-addressed wakes: {} (Matrix mention or reply {}, her id written as text {}, a name in the text {})", addressed["total"], addressed["mention_or_reply"], addressed["id_as_text"], addressed["name_in_text"]);
        let _ = writeln!(out, "- convergence of spoken lines: all {}, first half {}, second half {}", number(&metrics["convergence_lines"]["all"]), number(&metrics["convergence_lines"]["first_half"]), number(&metrics["convergence_lines"]["second_half"]));
        let _ = writeln!(out, "- convergence of prose: all {}, first half {}, second half {}", number(&metrics["convergence_prose"]["all"]), number(&metrics["convergence_prose"]["first_half"]), number(&metrics["convergence_prose"]["second_half"]));
        let _ = writeln!(out, "- work-talk share of Mind lines (heuristic): {}", number(&metrics["work_talk_share"]));
        let narration = &metrics["narration"];
        let _ = writeln!(out, "- narrations: {}; mean lexical overlap with what she heard {}; over {OVERLAP_FLAG}: {}; offering her options {}\n", narration["narrations"], number(&narration["mean_heard_overlap"]), narration["high_overlap"], narration["offers_options"]);
        let _ = writeln!(out, "| persona | wakes | messages | failed | silence rate | addressed | Interpreter calls | kept nothing | intentions added | intentions ready | identity changes | guard refusals | short-term at end |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|");
        if let Some(personas) = metrics["personas"].as_object() {
            for (name, row) in personas {
                let named = row["addressed"].as_object().map(|map| map.iter().map(|(who, count)| format!("{who} {count}")).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                let i = &row["interpreter"];
                let _ = writeln!(out, "| {name} | {} | {} | {} | {} | {named} | {} | {} | {} | {} | {} | {} | {} |", row["turns"], row["messages"], row["failed"], number(&row["silence_rate"]), i["calls"], i["kept_nothing"], i["intentions_added"], i["intentions_ready"], i["identity_changes"], i["refused"], i["short_term_at_end"]);
            }
        }
        let _ = writeln!(out, "\n### Interpreter by wake\n\n| round | persona | woke | status | what it did |\n|---|---|---|---|---|");
        for turn in run["turns"].as_array().into_iter().flatten().filter(|turn| turn["interpreter"].is_object()) {
            let _ = writeln!(out, "| {} | {} | {} | {} | {} |", turn["round"], turn["persona"].as_str().unwrap_or_default(), turn["woke"].as_str().unwrap_or_default(), turn["interpreter"]["status"].as_str().unwrap_or_default(), interpreter_words(&turn["did"]).join("; ").replace('|', "/"));
        }
        let _ = writeln!(out, "\n### Wakes by round\n\n| round | addressed by a human | a human line | addressed by a Mind | a Mind's line | beat |\n|---|---|---|---|---|---|");
        for row in metrics["wakes_by_round"].as_array().into_iter().flatten() {
            let causes = &row["causes"];
            let _ = writeln!(out, "| {} | {} | {} | {} | {} | {} |", row["round"], causes["addressed_by_human"], causes["human"], causes["addressed_by_mind"], causes["mind"], causes["beat"]);
        }
        let as_text = addressed["id_as_text_wakes"].as_array().cloned().unwrap_or_default();
        if !as_text.is_empty() {
            let _ = writeln!(out, "\nWakes whose only address was an id written as text (no mention, no reply):\n");
            for one in as_text {
                let by = one["by"].as_array().into_iter().flatten().map(|by| format!("{}: {}", by["from"].as_str().unwrap_or_default(), one_line(by["says"].as_str().unwrap_or_default()))).collect::<Vec<_>>().join("; ");
                let _ = writeln!(out, "- r{} {}: {by}", one["round"], one["persona"].as_str().unwrap_or_default());
            }
        }
        let transcript = run["transcript"].as_array().cloned().unwrap_or_default();
        let _ = writeln!(out, "\n### Representative lines\n");
        for line in representative(&transcript, REPRESENTATIVE_LINES) {
            let _ = writeln!(out, "{}", transcript_line(line));
        }
        let _ = writeln!(out, "\n### Transcript\n");
        for line in &transcript {
            let _ = writeln!(out, "{}", transcript_line(line));
        }
        let _ = writeln!(out, "\n### Turns\n");
        for turn in run["turns"].as_array().into_iter().flatten() {
            let _ = writeln!(out, "<details><summary>round {}, {} (woke: {}, {} turn, {}): {}</summary>\n", turn["round"], turn["persona"].as_str().unwrap_or_default(), turn["woke"].as_str().unwrap_or_default(), turn["kind"].as_str().unwrap_or_default(), turn["room"].as_str().unwrap_or_default(), turn["outcome"].as_str().unwrap_or_default());
            let report = &turn["report"];
            if let Some(error) = report.get("error") {
                let _ = writeln!(out, "**failed:** {}\n", error.as_str().unwrap_or_default());
            } else {
                if let Some(told) = report["last_outcome"]["told"].as_array().filter(|told| !told.is_empty()) {
                    let _ = writeln!(out, "What came of her last turn:\n\n````text\n{}\n````\n", told.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"));
                }
                let _ = writeln!(out, "Stimulus:\n\n````text\n{}\n````\n", report["packet"]["stimulus"].as_str().unwrap_or_default());
                turn_markdown(&mut out, &report["renders"][0]);
                if turn["interpreter"].is_object() {
                    let _ = writeln!(out, "Interpreter ({}): {}\n", turn["interpreter"]["status"].as_str().unwrap_or_default(), interpreter_words(&turn["did"]).join("; "));
                }
                flags_markdown(&mut out, turn);
            }
            let _ = writeln!(out, "</details>\n");
        }
    }
    let _ = writeln!(out, "## Total usage\n\n{}", usage_markdown(&usage_total(runs)));
    out
}

#[cfg(test)]
mod tests;
