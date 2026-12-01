//! The Select stage: what she can feel this turn. Code, deterministic for a seed, and the one owner of the
//! projection packet; the Projector model only renders what this chose.
//!
//! The Projector shows her self and her room: her persona state and what the mouth showed. Her Mind is not read
//! here; reaching into it is the Interpreter's, through its read tools, when wondering leads to reading.
//!
//! Every packet carries its fixed slots: what came of her last turn when there is one (`outcome`, first), identity, the
//! hour, her mood when it leans, her body (`body_lines`: her senses
//! and actuators from `embodiment`, and what this turn can do from `Affordance`), a bond line for each person
//! present (ending, for whoever turned to her this turn, with that act: `turned_to_her`), who has been talking to whom (`conversation`; its speech cues are the
//! Persona's and the Interpreter's, never the Projector's), and the stimulus. The rest comes from her
//! state's pools. The context is rendered in headed sections (`Section`), each saying what kind of text its lines are,
//! and every anchored thought by one renderer (`thought_line`). Her unresolved short-term notes are not drawn: every one
//! is shown first, under the notes' guard (`Pool::ShortTerm`, T6). Each other candidate is ordered by
//! `log(score) / T` plus Gumbel noise and included with probability `1 - exp(-score / inclusion_score)`, where
//! `score = salience × touch × relevance × unresolved × freshness`; then each pool's cap and the notes'
//! guard (`notes_bytes`, one guard per section, map 16.19.4) bound what is kept. A cap is a maximum, never a target: a pool with fewer candidates than its cap still
//! rotates. Nothing drawn decays with age: a crystallized memory, a value or a stance is as near as it ever was, and
//! comes forward by what the room is touching (`relevance`, a lexical overlap with the stimulus).
//!
//! Who a message is to is `address::is_for`'s, the rule the heartbeat woke her by, and nothing else here. People are
//! keyed by their full Matrix id; only the operator and the Minds of the swarm are keyed by the names their bonds use,
//! and an unbonded speaker is shown by the display name the mouth reports, quoted and escaped, with the Matrix id after
//! it, never under a bonded person's name. Every message body and display name is rendered by one escape (`spoken`, a
//! JSON string), so no text can forge a line; speaker and room come from the mouth's metadata alone.
//!
//! What presses on her, what she means to do and what she feels are shown as fixed lines, never drawn: her strongest drives
//! (`Pool::Pressure`), her ready intentions (`Pool::Intention`), her strongest named feelings in the mood line, her read of a
//! person and what last moved a bond on its bond line, a bond line for each person the lines she is shown name though absent,
//! and her standing tendencies with her identity (`tendencies`). All of it is her state's own text, in words and never numbers,
//! and never someone else's words (I16.7). Never read: `privateNotes` and `provenance`. Whether an item is private, and
//! whom it concerns, is read by one function (`concerns`); how a private item reaches the packet, by one other (`scope`).

use std::collections::BTreeSet;
use std::fmt::Write as _;

use chrono::{DateTime, Timelike, Utc};
use serde::Serialize;
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use super::Affordance;
use super::domain::{About, Digest, Item, floor_minute};
use super::exchange::{self, Exchange};
use super::outcome::Outcome;
use super::tuning::{LensWeights, Tuning};
use crate::address::localpart;

/// Touch: what the room is touching.
const TOUCH_PRESENT: f64 = 1.0;
const TOUCH_ROOM: f64 = 0.6;
const TOUCH_ELSE: f64 = 0.3;
/// The salience of an item that carries none.
const SALIENCE_UNSTATED: f64 = 0.5;
/// A move of mood or need below this is no move.
const MOVE_MIN: f64 = 0.03;
/// Incubation's unresolved factor caps here.
const INCUBATION_UNRESOLVED_MAX: f64 = 2.0;
/// The most bytes a bond's name or kind takes in its line.
const NAME_BYTES: usize = 80;
/// The most words, and bytes, of a display name the Projector is told a person she has no bond with by (K53, `Who`).
/// The most drives and the most ready intentions a packet shows: the strongest, by intensity (urgency) and what the room touches.
const PRESSURES_SHOWN: usize = 2;
const INTENTIONS_SHOWN: usize = 2;
/// The most feelings the mood line names, each above `FEELING_MIN` after decay.
const FEELINGS_SHOWN: usize = 2;
const FEELING_MIN: f64 = 0.25;
/// A standing tendency shows above this value; `TENDENCIES_BYTES` holds the lot, heading included.
const TENDENCY_MIN: f64 = 0.3;
pub(crate) const TENDENCIES_BYTES: usize = 360;
/// The fewest bytes a tendency line is clipped to when the room left is short; with less, it is left out. Either way its
/// id is reported as clipped.
const TENDENCY_LEAST: usize = 48;
/// The most a bond line's clauses take of her read of the person and of what last moved the bond: each is left out, with the
/// other, when the line with them would pass what the people's guard allows one bond (`bond_allowance`).
const READ_SUMMARY_BYTES: usize = 120;
const SHIFT_BYTES: usize = 120;
const WHO_WORDS: usize = 3;
const WHO_BYTES: usize = 32;
/// The most bytes the line naming the unbonded people present takes.
const ALSO_HERE_BYTES: usize = 300;
/// The fewest bytes the pronoun line is clipped to when Here's room is short: its head and one name. Less is left out.
const PRONOUNS_LEAST: usize = "- pronouns: ".len() + NAME_BYTES;
/// A body entry the guard would cut to this many bytes or fewer says nothing, and is left out.
const BODY_ENTRY_MIN: usize = 40;
/// The fewest bytes of her words an outcome line past its guard keeps: less says nothing, and the line is left out.
const OUTCOME_QUOTE_MIN: usize = 40;

/// Her pronouns as the packet speaks of her (from `presentation.pronouns`: he, she, or they for anything else, "any"
/// included), with the verb forms that agree with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Forms {
    pub subj: &'static str,
    pub cap_subj: &'static str,
    pub obj: &'static str,
    pub poss: &'static str,
    pub be: &'static str,
    pub has: &'static str,
    /// The present tense's third-person `s`: "wants" or "want".
    pub s: &'static str,
}

pub(crate) fn forms(state: &Value) -> Forms {
    let pronouns = text(state, &["presentation", "pronouns"]).to_lowercase();
    match pronouns.split(|c: char| !c.is_alphabetic()).find(|word| !word.is_empty()).unwrap_or_default() {
        "he" => Forms { subj: "he", cap_subj: "He", obj: "him", poss: "his", be: "is", has: "has", s: "s" },
        "she" => Forms { subj: "she", cap_subj: "She", obj: "her", poss: "her", be: "is", has: "has", s: "s" },
        _ => Forms { subj: "they", cap_subj: "They", obj: "them", poss: "their", be: "are", has: "have", s: "" },
    }
}

/// A text in her pronouns (map 16.19.7): the tuning's guidance names her by the fields of `Forms` in braces (`{subj}`,
/// `{obj}`, `{poss}`; `{cap_subj}` and `{cap_poss}` to begin a sentence; `{be}`, `{has}` and `{s}` where a verb agrees),
/// and code fills them, so one file serves every Mind and none is called "she" who is not.
pub(crate) fn voiced(text: &str, her: Forms) -> String {
    let cap_poss = capitalized(her.poss);
    [("{subj}", her.subj), ("{cap_subj}", her.cap_subj), ("{obj}", her.obj), ("{poss}", her.poss), ("{cap_poss}", cap_poss.as_str()), ("{be}", her.be), ("{has}", her.has), ("{s}", her.s)].iter().fold(text.to_owned(), |text, &(mark, word)| text.replace(mark, word))
}

/// What kind of turn the packet is for. The stimulus and nothing else differs between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    Chat,
    Beat,
    FollowUp,
    Reflection,
}

/// One line of a room: a message or a line of its tail. `event` is the mouth's id of it (empty when the mouth gave none);
/// `reply` is the line it replies to, as the mouth quoted it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RoomLine {
    pub room: String,
    pub sender: String,
    pub display: String,
    pub text: String,
    pub at_ms: u64,
    pub to_her: bool,
    pub event: String,
    pub reply: Option<Replied>,
}

/// The line a reply answers (map 16.20.8 (D)): its event, who said it, and its words as the mouth quoted them, none when
/// it quoted none (redacted, edited, or not text); `at_cap` when the quote reached the mouth's cap and the line may run on.
/// Every Matrix client shows it above the reply; so does every line rendered here, unless the same page lists that line
/// whole, where the reply names it instead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Replied {
    pub event: String,
    pub sender: String,
    pub text: Option<String>,
    pub at_cap: bool,
}

/// The room as the mouth showed it: new messages, and the recent tail.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Room {
    pub messages: Vec<RoomLine>,
    pub tail: Vec<RoomLine>,
    /// The lines of the other rooms this wake holds (every waking room but the turn's): the Persona reads them verbatim and the
    /// Projector is told only who turned to her there and when (`turned_to_her`), never what was said (`persona-projector-who-not-words`).
    pub elsewhere: Vec<RoomLine>,
    /// The room the turn is in, when it is one room.
    pub here: Option<String>,
    /// When she last heard from people, by Matrix id, beyond what the tail shows: a fixture's table (`mind-persona project
    /// --room`). The live turn has none yet; the tail is its only source.
    pub last_heard: Vec<(String, u64)>,
    /// The rooms the mouth called direct messages (a delivery's `is_direct`), by the key the lines carry.
    pub direct: Vec<String>,
    /// The rooms that are hers, by key: the caller's (a simulation's plan); the live body records none yet.
    pub own: Vec<String>,
}

/// Who a room's audience is, for what she may say there: a direct message, a room of her own, or a public room.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RoomKind {
    Direct,
    Own,
    Public,
}

impl RoomKind {
}

/// What earlier turns left: the ids each of the last projections selected, oldest first, her state at her last turn
/// (movement is measured against it), and what came of her last turn (`outcome`, from its record). Her past lines are
/// not here: in this conversation they reach her through the exchange block of her view, and never the Projector, since
/// a line of hers can carry someone else's words (map 16.30.10, Soul's finding 9). The commit's
/// trace v2 (C3c) is its source; until then only what a caller carried: the simulation's earlier turns, a harness
/// fixture's record.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct History {
    pub recent: Vec<Vec<String>>,
    pub previous: Option<Value>,
    pub last: Option<Outcome>,
}

/// Who the people of a room are to her.
#[derive(Clone, Copy)]
pub(crate) struct People<'a> {
    pub operators: &'a [String],
    /// The Matrix ids of the swarm's Minds: their bonds name them by localpart.
    pub minds: &'a [String],
    pub own_sender: &'a str,
}

impl People<'_> {
    /// The key a person goes by in her state, from a sender or from either spelling a seed may use: the operator's
    /// Matrix id is `operator`, a Mind of the swarm's is her handle (`@kiko:gamecult.org` is `kiko`), anyone else's is
    /// the full Matrix id, so `@libby:evil.example` is never Libby; a bare key (`operator`, `kiko`) is itself. One
    /// operator is assumed: every operator id is `operator`.
    pub(crate) fn person_of(&self, id: &str) -> String {
        let id = id.trim();
        if self.operators.iter().any(|operator| operator == id) {
            "operator".into()
        } else if self.minds.iter().any(|mind| mind == id) {
            localpart(id).to_lowercase()
        } else {
            id.to_lowercase()
        }
    }
}

pub(crate) struct Inputs<'a> {
    pub kind: TurnKind,
    pub state: &'a Value,
    pub room: &'a Room,
    pub history: &'a History,
    /// A follow-up's finding.
    pub observation: Option<&'a str>,
    pub people: People<'a>,
    pub now: DateTime<Utc>,
    pub seed: u64,
    /// What this turn can do (`super::affordances`).
    pub affordances: &'a [Affordance],
    /// What moved in her domain lately, every item of the window, newest first (`domain::digest`, map 16.22.2): none when
    /// moved, and when the read failed, which the report says.
    pub domain: Option<&'a Digest>,
    /// What she has said and read in this conversation (`exchange::exchange_of`, map 16.24.1, K26): none when the turn has
    /// no room or no records.
    pub exchange: Option<&'a Exchange>,
}

/// Where a turn begins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Lens {
    BodyAndHour,
    PersonPresent(String),
    UnresolvedWant,
    MemorySurfacing,
    Wondering,
}

impl Lens {
    /// The lens as the domain guidance's "begin from …", in her pronouns.
    pub(crate) fn words(&self, forms: &Forms) -> String {
        match self {
            Self::BodyAndHour => format!("how {} {}, here, at this hour", forms.subj, forms.be),
            Self::PersonPresent(name) => format!("{name}, who is here"),
            Self::UnresolvedWant => format!("something {} still want{} and {} not got", forms.subj, forms.s, forms.has),
            Self::MemorySurfacing => format!("a memory coming back to {}", forms.obj),
            Self::Wondering => format!("something {} {} been wondering about", forms.subj, forms.has),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pool {
    /// Her unresolved short-term notes: never drawn, every one shown first under the notes' guard (T6).
    ShortTerm,
    /// Her strongest drives: never drawn, the strongest `PRESSURES_SHOWN` shown (map 16.38.8).
    Pressure,
    /// Her ready intentions: never drawn, the most urgent `INTENTIONS_SHOWN` shown.
    Intention,
    MemoriesAboutPresent,
    OtherMemories,
    Needs,
    Incubation,
    Stance,
    Value,
}

/// One selected item: its id goes to the trace, never to the narration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Pick {
    pub id: String,
    pub pool: Pool,
    /// `ln(score)`.
    pub log_score: f64,
}

/// The projection packet: what the Projector is shown, and what chose it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Packet {
    pub kind: TurnKind,
    pub seed: u64,
    pub lens: Lens,
    /// Her name and pronouns: all the Persona and the Interpreter are told of who she is.
    pub name: String,
    /// Her voice summary, for the Projector alone (map 16.4, I16.1): it reaches her prose only as the Projector rendered
    /// it, so no other stage's prompt is built from it.
    pub voice: String,
    /// Her standing tendencies in words, for the Projector alone, shown with her identity: empty when none stands.
    pub tendencies: String,
    pub context: String,
    /// What each section of the context took, and which guards bound.
    pub sections: Sections,
    /// What reached her as typed lines, the words quoted: the Interpreter's and the report's, never the Projector's.
    pub stimulus: String,
    /// What reaches her on a turn no one spoke to her, as the Projector is shown it under its own heading: on a beat,
    /// that nothing addressed her and whom she last heard from; a follow-up's finding; a reflection's stock-take. Empty
    /// on a chat turn, whose who, where and when is a line of Here and now (map 16.20.1). Never the words said to her
    /// (I16.7).
    pub arrival: String,
    /// The speech cues of the conversation (`conversation`, map 16.20.2): the Persona's, at the head of what she reads
    /// after the stream, and the Interpreter's, beside the room. Never the Projector's (I16.12). Empty when none.
    pub speaking: String,
    /// What was said to her, verbatim, rendered by code for the Persona stage: a chat turn's messages, a beat's recent
    /// room lines.
    pub heard: String,
    /// On a chat turn someone turned to her: what she reads after the stream in place of `heard`, the Persona's alone.
    /// For each person who turned to her, a bridge that picks up the arrival in its own terms (`bridge`), then their new
    /// lines, verbatim; then the others' new lines, then the room's earlier lines. The same lines as `heard`, from the
    /// same selection. Empty on every other turn.
    pub bridged: String,
    /// What the other waking rooms said, verbatim, rendered for the Persona after the room: who, where and when, then the words. Empty with no other waking room.
    pub elsewhere: String,
    /// The event of each line `elsewhere` shows: the other waking rooms' lines that fit `heard_bytes`, which are the ones she was shown.
    pub elsewhere_shown: Vec<String>,
    /// Bytes the messages to her took past the stimulus and heard caps: verbatim beats the cap.
    pub overflow: Overflow,
    pub present: Vec<String>,
    /// Every typed id the packet's lines name: the selected items' and the bonds' of the people present.
    pub ids: Vec<String>,
    pub selected: Vec<Pick>,
    /// Her pronouns, for the words the prompts speak of her in.
    #[serde(skip)]
    pub forms: Forms,
    /// Whom she may mention or reply to: the people this packet showed her from the room, (label, Matrix id).
    pub people: Vec<(String, String)>,
    /// What this turn can do: the body section's turn line and the Interpreter's "What she can do here" are both
    /// rendered from it (`turn_words`).
    pub affordances: Vec<Affordance>,
    /// The one room she may speak in this turn, and its kind.
    pub room: Option<String>,
    pub room_kind: RoomKind,
    /// Who reads what she posts in a direct message, by name (`name_of`): the others its lines show in it, since Matrix
    /// tells her body no membership (`members`). Her speech form names them (K62). Empty in any other room.
    pub readers: Vec<String>,
    /// The bodies of the lines others wrote that she was shown this turn, without speakers or rooms: a chat turn's messages
    /// and the earlier lines from others its `heard` shows her (map 16.20.3), a beat's tail lines. Never a line of her own:
    /// her posted words are not what she was sent (B2). What an echo is measured against.
    pub bodies: Vec<String>,
    /// The words of each private item this packet shows her as known privately: none of them may be said in this room.
    pub private: Vec<String>,
    /// What a byte guard cut (map 16.8): the ids of the bonds and items whose words it clipped, and `(identity)` when it
    /// clipped her name or voice. Empty for a seed written to the standard's targets.
    pub clipped: Vec<String>,
    /// The lines of hers she may add to this turn, for the Interpreter alone (map 16.17).
    pub amendable: Vec<Amendable>,
    /// The lines of others she may reply to this turn, for the Interpreter alone (map 16.20.8 (D), K20).
    pub quotable: Vec<Quotable>,
    /// The lines of her domain the packet shows her, for the Interpreter's view by id (map 16.22.2).
    pub domain: Vec<DomainLine>,
    /// The window the domain section shows and what it left out: the report's, never a model's.
    pub domain_shown: DomainShown,
    /// What is in front of her this moment besides the room (map 16.23.1, 16.29.10): what came of her last turn, her words
    /// verbatim; her side of the conversation; then her domain, rendered by code, whole and without ids, for the Persona after the
    /// narration. Never the Projector's.
    pub in_view: String,
    /// When the turn is, unix ms: when the lines she posts this turn were written.
    pub now_ms: u64,
    /// Her own Matrix id: her pronouns are not listed among the people named (`named_pronouns`).
    pub own_sender: String,
    /// Every read she made in this conversation, shown or not, found or not (K26, Soul's R7): never made again, and
    /// marked for the Interpreter.
    pub already_read: Vec<exchange::Tried>,
    /// The reads refused in this conversation, as `kind target (why)` (Soul's R8): for the Interpreter, never named again.
    pub refused_reads: Vec<String>,
    /// What came of her last turn that the outcome's guard left out of her view, whole: counted in its last line and
    /// reported here (map 16.20.5, I16.11, 16.29.10), never shown to a model.
    pub unshown: Vec<String>,
    /// Her short-term notes this packet shows (map 16.35.4, T6), by id (`m1`, `m2`), for the Interpreter alone, which may
    /// name one as settled (`resolve`); a crystallized memory is never listed, since no turn settles one. A note the scope
    /// omits or the notes' guard leaves out is not shown, so it is not listed; one framed as private keeps its framing.
    pub memories: Vec<Remembered>,
}

/// A memory of hers this packet recalls (map 16.35.4): its id in the Interpreter's list, the state entry it is, and its
/// words as the packet shows them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Remembered {
    pub id: String,
    pub entry: String,
    pub words: String,
}

/// A line of hers she may add to (map 16.17): one her last turn posted, in the turn's room only. The Interpreter cites it by `id` (`a1`, `a2`); `event` is the actuator's handle on it, never shown to a model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Amendable {
    pub id: String,
    pub event: String,
    pub room: String,
    pub text: String,
}

/// A line of someone else's she may reply to (K20): one this packet shows her, in the turn's room. The Interpreter cites it
/// by `id` (`q1`, `q2`); `event` is the actuator's handle on it, never shown to a model. A reply posts her own words with the
/// relation to it, and the room shows the line, with who said it, above hers: no code writes words in her name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Quotable {
    pub id: String,
    pub event: String,
    pub room: String,
    /// Who said it, as the packet names them (`name_of`), and their Matrix id.
    pub who: String,
    pub sender: String,
    pub at_ms: u64,
    pub text: String,
}

/// A line of her domain as this packet shows it (map 16.22.2): by `id` (`d1`, `d2`) in the Interpreter's view only, so a
/// read can name it (16.22.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct DomainLine {
    pub id: String,
    pub line: String,
    /// What it is about, for a read of it (16.22.3).
    pub about: About,
}

/// The window the domain section shows (its opening, none when no section), how many items of the read it left out by
/// shrinking the window, and why it was left out whole, when it was.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct DomainShown {
    pub since: Option<String>,
    pub left_out: usize,
    pub omitted: Option<&'static str>,
}

/// What the messages to her cost past the caps: bytes over the stimulus and heard caps, the older messages to her the
/// `addressed_bytes` ceiling left out, and the bytes clipped from a single message larger than the ceiling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Overflow {
    pub stimulus: usize,
    pub heard: usize,
    pub said_to_her_not_shown: usize,
    pub clipped_bytes: usize,
}

struct Candidate {
    id: String,
    pool: Pool,
    line: String,
    /// The item's words as the line shows them: framed as known privately when it is private here.
    words: String,
    log_score: f64,
    /// The item's words, when the line shows them as known privately.
    private: Option<String>,
    /// Whether `item_bytes` cut its words.
    clipped: bool,
}

// ---------------------------------------------------------------------------------------------
// Reading her state.

pub(crate) fn text<'a>(value: &'a Value, path: &[&str]) -> &'a str {
    path.iter().try_fold(value, |at, key| at.get(*key)).and_then(Value::as_str).unwrap_or_default().trim()
}

fn number(value: &Value, path: &[&str]) -> Option<f64> {
    path.iter().try_fold(value, |at, key| at.get(*key)).and_then(Value::as_f64)
}

fn items<'a>(value: &'a Value, path: &[&str]) -> &'a [Value] {
    path.iter().try_fold(value, |at, key| at.get(*key)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn live(item: &Value) -> bool {
    !matches!(text(item, &["status"]), "retired" | "cooled" | "resolved")
}

fn time(item: &Value) -> Option<DateTime<Utc>> {
    ["updatedAt", "createdAt"].iter().find_map(|key| DateTime::parse_from_rfc3339(text(item, &[key])).ok()).map(|at| at.with_timezone(&Utc))
}

/// `text` cut to at most `max` bytes on a grapheme boundary, with an ellipsis where it was cut.
pub(crate) fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.len() <= max {
        return text.to_owned();
    }
    let room = max.saturating_sub('…'.len_utf8());
    let end = text.grapheme_indices(true).map(|(at, grapheme)| at + grapheme.len()).take_while(|end| *end <= room).last().unwrap_or(0);
    format!("{}…", &text[..end])
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words of a text that can carry a topic: four letters or more, lowercased.
fn content_words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|word| word.chars().count() >= 4).map(str::to_lowercase).collect()
}

/// `ln(1 + min(1, shared / 3))`: how much of an item the room is touching, by the content words it shares with the
/// stimulus. Lexical and cheap; no embedder.
fn relevance_log(item_text: &str, touching: &BTreeSet<String>) -> f64 {
    let shared = content_words(item_text).intersection(touching).count();
    (1.0 + (shared as f64 / 3.0).min(1.0)).ln()
}

/// A message body or a display name as every line renders it: a JSON string, quotes, backslashes and every control
/// character escaped (`\n`, `\t`, `\r`, `\u…`, and the Unicode line separators too), so no text can end its line or
/// start another, and the escape is reversible: nothing is dropped.
pub(crate) fn spoken(text: &str) -> String {
    crate::persona::quoted(text)
}

// ---------------------------------------------------------------------------------------------
// Numbers as words.

fn trust_words(trust: f64) -> &'static str {
    match trust {
        t if t < 0.2 => "little trust",
        t if t < 0.45 => "guarded trust",
        t if t < 0.7 => "fair trust",
        t if t < 0.85 => "solid trust",
        _ => "deep trust",
    }
}

fn friction_words(tension: f64) -> &'static str {
    match tension {
        t if t < 0.05 => "easy between them",
        t if t < 0.25 => "a little friction",
        t if t < 0.5 => "real friction",
        _ => "heavy friction",
    }
}

fn strength_words(intensity: f64) -> &'static str {
    match intensity {
        i if i < 0.25 => "faint",
        i if i < 0.5 => "present",
        i if i < 0.75 => "strong",
        _ => "pressing",
    }
}

/// The three mood axes: name, the word for higher, the word for lower.
const MOOD_AXES: [(&str, &str, &str); 3] = [("valence", "lighter", "heavier"), ("arousal", "more keyed up", "more settled"), ("dominance", "more in command of things", "more at their mercy")];

/// A mood axis this close to her baseline (or, with no baseline, to middling) is no lean, and is left out.
const MOOD_LEVEL_MIN: f64 = 0.15;

fn activation(state: &Value, axis: &str) -> Option<f64> {
    number(state, &["activationProfile", "situationalState", axis, "currentActivation"])
}

fn baseline(state: &Value, axis: &str) -> Option<f64> {
    number(state, &["activationProfile", "situationalState", axis, "mean"])
}

/// The tone of her mood as change since her last turn. With no last turn to measure from, each axis is measured against her own baseline
/// (its trait vector's `mean`), or against middling where it carries none, and only an axis that leans more than
/// `MOOD_LEVEL_MIN` is said. None when nothing leans, or her state carries no mood: an absence is left out of the packet,
/// never narrated.
fn mood_tone(state: &Value, previous: Option<&Value>) -> Option<String> {
    let now: Vec<(usize, f64)> = MOOD_AXES.iter().enumerate().filter_map(|(at, (axis, ..))| activation(state, axis).map(|value| (at, value))).collect();
    if now.is_empty() {
        return None;
    }
    let Some(previous) = previous else {
        let (mut usual, mut middling): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
        for (at, value) in &now {
            let (axis, up, down) = MOOD_AXES[*at];
            let mean = baseline(state, axis);
            let lean = value - mean.unwrap_or(0.5);
            if lean.abs() > MOOD_LEVEL_MIN {
                (if mean.is_some() { &mut usual } else { &mut middling }).push(if lean > 0.0 { up } else { down });
            }
        }
        let obj = forms(state).obj;
        let parts: Vec<String> = [(usual, format!("than usual for {obj}")), (middling, "than middling".to_owned())].into_iter().filter(|(words, _)| !words.is_empty()).map(|(words, than)| format!("{} {than}", words.join(", "))).collect();
        return (!parts.is_empty()).then(|| parts.join("; "));
    };
    let moves: Vec<&str> = now
        .iter()
        .filter_map(|(at, value)| {
            let (axis, up, down) = MOOD_AXES[*at];
            let before = activation(previous, axis)?;
            match value - before {
                change if change >= MOVE_MIN => Some(up),
                change if change <= -MOVE_MIN => Some(down),
                _ => None,
            }
        })
        .collect();
    let poss = forms(state).poss;
    Some(if moves.is_empty() { format!("where it was at {poss} last turn") } else { format!("{} than at {poss} last turn", moves.join(", ")) })
}

/// Her strongest named feelings (`affect.moodDimensions`) above `FEELING_MIN` after decay, each with what it is about: the
/// bond's label when the source names a person she is bound to, else the source's words. A value is read as it is now, never
/// as stored (`decayed`). None when no feeling stands.
fn feelings_line(inputs: &Inputs) -> Option<String> {
    let mut felt: Vec<(f64, String)> = items(inputs.state, &["affect", "moodDimensions"])
        .iter()
        .filter_map(|feeling| {
            let name = one_line(text(feeling, &["name"]));
            let hours = time(feeling).map_or(0.0, |at| (inputs.now - at).num_milliseconds() as f64 / 3_600_000.0);
            let value = super::commit::decayed(number(feeling, &["value"])?, hours);
            if name.is_empty() || value <= FEELING_MIN {
                return None;
            }
            let source = one_line(text(feeling, &["source"]));
            let person = inputs.people.person_of(&source);
            let bound = items(inputs.state, &["affect", "socialBonds"]).iter().find(|bond| live(bond) && inputs.people.person_of(text(bond, &["object", "id"])) == person).map(|bond| text(bond, &["object", "label"])).filter(|label| !label.is_empty());
            let about = bound.unwrap_or(&source);
            let about = if about.is_empty() { String::new() } else { format!(" about {}", clip(&one_line(about), NAME_BYTES)) };
            Some((value, format!("{} {}{about}", strength_words(value), clip(&name, NAME_BYTES))))
        })
        .collect();
    felt.sort_by(|a, b| b.0.total_cmp(&a.0));
    let words: Vec<String> = felt.into_iter().take(FEELINGS_SHOWN).map(|(_, words)| words).collect();
    (!words.is_empty()).then(|| format!("carrying {}", words.join(" and ")))
}

/// Her mood: its tone, then the feelings she carries. None when neither stands: an absence is left out, never narrated.
fn mood_line(inputs: &Inputs) -> Option<String> {
    let parts: Vec<String> = [mood_tone(inputs.state, inputs.history.previous.as_ref()), feelings_line(inputs)].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| format!("- mood: {}", parts.join("; ")))
}

fn need_movement(need: &Value, previous: Option<&Value>, poss: &str) -> String {
    let intensity = number(need, &["intensity"]).unwrap_or(SALIENCE_UNSTATED);
    let before = previous.and_then(|previous| items(previous, &["affect", "needs"]).iter().find(|old| text(old, &["id"]) == text(need, &["id"])).and_then(|old| number(old, &["intensity"])));
    match before.map(|before| intensity - before) {
        Some(change) if change >= MOVE_MIN => format!("growing since {poss} last turn"),
        Some(change) if change <= -MOVE_MIN => format!("easing since {poss} last turn"),
        Some(_) => "where it was".into(),
        None => strength_words(intensity).into(),
    }
}

// ---------------------------------------------------------------------------------------------
// The seeded draw: splitmix64, so a turn id replays.

pub(crate) struct Draw(pub(crate) u64);

impl Draw {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in (0, 1).
    fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    fn gumbel(&mut self) -> f64 {
        -(-self.unit().ln()).ln()
    }
}

fn draw_lens(weights: &LensWeights, present: &[Who], candidates: &[Candidate], draw: &mut Draw) -> Lens {
    let has = |pools: &[Pool]| candidates.iter().any(|candidate| pools.contains(&candidate.pool));
    let options = [
        (weights.body_and_hour, Lens::BodyAndHour),
        (if present.is_empty() { 0.0 } else { weights.person_present }, Lens::PersonPresent(present.first().map(Who::to_string).unwrap_or_default())),
        (if has(&[Pool::Needs, Pool::Incubation]) { weights.unresolved_want } else { 0.0 }, Lens::UnresolvedWant),
        (if has(&[Pool::ShortTerm, Pool::MemoriesAboutPresent, Pool::OtherMemories]) { weights.memory_surfacing } else { 0.0 }, Lens::MemorySurfacing),
        (if has(&[Pool::Incubation]) { weights.wondering } else { 0.0 }, Lens::Wondering),
    ];
    let total: f64 = options.iter().map(|(weight, _)| weight.max(0.0)).sum();
    let mut at = draw.unit() * total;
    for (weight, lens) in &options {
        let weight = weight.max(0.0);
        if weight > 0.0 && at < weight {
            return lens.clone();
        }
        at -= weight;
    }
    Lens::BodyAndHour
}

// ---------------------------------------------------------------------------------------------
// Candidates.

/// `ln(base ^ k)`, k the times `id` was shown in the last `freshness_window` projections: 0 when never shown, minus
/// infinity when the base is 0 and it was shown at all.
fn freshness_log(id: &str, history: &History, tuning: &Tuning) -> f64 {
    let window = &history.recent[history.recent.len().saturating_sub(tuning.select.freshness_window)..];
    let shown = window.iter().filter(|ids| ids.iter().any(|seen| seen == id)).count();
    if shown == 0 { 0.0 } else { tuning.select.freshness_base.powi(i32::try_from(shown).unwrap_or(i32::MAX)).ln() }
}

fn in_room(item: &Value, here: Option<&str>) -> bool {
    here.is_some_and(|here| items(item, &["tags"]).iter().filter_map(Value::as_str).any(|tag| tag.strip_prefix("room:") == Some(here)))
}

fn about_present(people: &People, item: &Value, present: &BTreeSet<String>) -> bool {
    let target = people.person_of(text(item, &["target", "id"]));
    present.contains(&target) || items(item, &["tags"]).iter().filter_map(Value::as_str).filter_map(|tag| tag.strip_prefix("about:")).any(|id| present.contains(&people.person_of(id)))
}

fn candidates(inputs: &Inputs, tuning: &Tuning, present: &BTreeSet<String>, touching: &BTreeSet<String>) -> Vec<Candidate> {
    let state = inputs.state;
    let here = inputs.room.here.as_deref();
    let item_bytes = tuning.select.item_bytes;
    let her = forms(state);
    let mut out = Vec::new();
    // Every item passes `scope` here: left out, its words shown as known privately, or as written; then its words are
    // held to `item_bytes`, here and nowhere else. `line` renders the item around its words.
    let mut push = |id: &str, pool: Pool, scope: Scope, words: &str, line: &dyn Fn(&str) -> String, salience: f64, relevance: f64, touch: f64, unresolved: f64| {
        if id.is_empty() || salience <= 0.0 {
            return;
        }
        let (shown, private) = match scope {
            Scope::Omitted => return,
            Scope::Framed => (format!("{} knows privately: {words}", her.subj), Some(one_line(words))),
            Scope::Plain => (words.to_owned(), None),
        };
        // A short-term note, a drive or an intention is never drawn, so how often it was shown says nothing of it.
        let fresh = if matches!(pool, Pool::ShortTerm | Pool::Pressure | Pool::Intention) { 0.0 } else { freshness_log(id, inputs.history, tuning) };
        let log_score = salience.ln() + relevance + touch.ln() + unresolved.ln() + fresh;
        let words = clip(&shown, item_bytes);
        out.push(Candidate { id: id.to_owned(), pool, line: line(&words), words, log_score, private, clipped: shown.trim().len() > item_bytes });
    };
    let scoped = |item: &Value| scope(inputs, concerns(&inputs.people, item).as_ref(), present);

    let crystallized = items(state, &["thoughtMemory", "memories"]).iter().map(|memory| (memory, false));
    let memories = crystallized.chain(items(state, &["thoughtMemory", "shortTerm"]).iter().map(|memory| (memory, true)));
    for (memory, short_term) in memories.filter(|(memory, _)| live(memory)) {
        let about = about_present(&inputs.people, memory, present);
        let pool = match (short_term, about) {
            (true, _) => Pool::ShortTerm,
            (false, true) => Pool::MemoriesAboutPresent,
            (false, false) => Pool::OtherMemories,
        };
        let touch = if about { TOUCH_PRESENT } else if in_room(memory, here) { TOUCH_ROOM } else { TOUCH_ELSE };
        let words = thought_words(memory);
        if words.is_empty() {
            continue;
        }
        let salience = number(memory, &["intensity"]).unwrap_or(SALIENCE_UNSTATED);
        // A memory comes forward by what the room touches. A short-term note's score only orders it among her notes past
        // the guard (T6): who it is about, how much it matters and what the room touches, never its age.
        push(text(memory, &["id"]), pool, scoped(memory), &words, &|words: &str| thought_line("memory", memory, None, words), salience, relevance_log(&words, touching), touch, 1.0);
    }

    for need in items(state, &["affect", "needs"]).iter().filter(|need| live(need)) {
        let words = thought_words(need);
        if words.is_empty() {
            continue;
        }
        let intensity = number(need, &["intensity"]).unwrap_or(SALIENCE_UNSTATED);
        let movement = need_movement(need, inputs.history.previous.as_ref(), her.poss);
        push(text(need, &["id"]), Pool::Needs, scoped(need), &words, &|words: &str| thought_line("need", need, Some(&movement), words), intensity, 0.0, TOUCH_ELSE, 1.0 + intensity);
    }

    // Her drives and her ready intentions: fixed lines, the strongest of each shown (`select`), so she feels what presses on
    // her and what she means to do each wake, drawn or not.
    for pressure in items(state, &["agencyPressure", "pressures"]).iter().filter(|pressure| live(pressure)) {
        let words = thought_words(pressure);
        if words.is_empty() {
            continue;
        }
        let intensity = number(pressure, &["intensity"]).unwrap_or(SALIENCE_UNSTATED);
        // The kind already says "pressing": a drive at its strongest is not told so twice.
        let movement = Some(need_movement(pressure, inputs.history.previous.as_ref(), her.poss)).filter(|movement| movement != "pressing");
        push(text(pressure, &["id"]), Pool::Pressure, scoped(pressure), &words, &|words: &str| thought_line("pressing", pressure, movement.as_deref(), words), intensity, relevance_log(&words, touching), TOUCH_ELSE, 1.0);
    }

    let unexpired = |action: &Value| DateTime::parse_from_rfc3339(text(action, &["expiresAt"])).map_or(true, |at| at > inputs.now);
    for action in items(state, &["candidateActions", "actions"]).iter().filter(|action| live(action) && text(action, &["readiness"]) == "ready" && unexpired(action)) {
        let words = thought_words(action);
        if words.is_empty() {
            continue;
        }
        push(text(action, &["id"]), Pool::Intention, scoped(action), &words, &|words: &str| thought_line("means to do", action, None, words), number(action, &["urgency"]).unwrap_or(SALIENCE_UNSTATED), relevance_log(&words, touching), TOUCH_ELSE, 1.0);
    }

    for wondering in items(state, &["thoughtMemory", "incubation"]).iter().filter(|item| live(item)) {
        let words = thought_words(wondering);
        if words.is_empty() {
            continue;
        }
        let days = time(wondering).map_or(0.0, |at| (inputs.now - at).num_seconds().max(0) as f64 / 86_400.0);
        let touch = if about_present(&inputs.people, wondering, present) { TOUCH_PRESENT } else { TOUCH_ELSE };
        let unresolved = (1.0 + days / 7.0).min(INCUBATION_UNRESOLVED_MAX);
        push(text(wondering, &["id"]), Pool::Incubation, scoped(wondering), &words, &|words: &str| thought_line("wondering", wondering, None, words), number(wondering, &["intensity"]).unwrap_or(SALIENCE_UNSTATED), 0.0, touch, unresolved);
    }

    for stance in items(state, &["affect", "doctrineStances"]).iter().filter(|stance| live(stance)) {
        let words = thought_words(stance);
        if words.is_empty() {
            continue;
        }
        let touch = if about_present(&inputs.people, stance, present) { TOUCH_PRESENT } else { TOUCH_ELSE };
        let relevance = relevance_log(&words, touching);
        push(text(stance, &["id"]), Pool::Stance, scoped(stance), &words, &|words: &str| thought_line("stance", stance, None, words), number(stance, &["intensity"]).unwrap_or(SALIENCE_UNSTATED), relevance, touch, 1.0);
    }

    // A value has no target, tags or extensions in the schema, so nothing can mark it private; one that carries a mark
    // anyway is not a valid value and is refused, never rendered.
    for value in items(state, &["values"]).iter().filter(|value| concerns(&inputs.people, value).is_none() && (!text(value, &["label"]).is_empty() || !text(value, &["summary"]).is_empty())) {
        let id = text(value, &["id"]);
        let label = clip(text(value, &["label"]), NAME_BYTES);
        let line = |summary: &str| match (label.is_empty(), summary.is_empty()) {
            (false, false) => format!("- value [{id}] {label}: {summary}"),
            (false, true) => format!("- value [{id}] {label}"),
            _ => format!("- value [{id}]: {summary}"),
        };
        let relevance = relevance_log(&format!("{} {}", text(value, &["label"]), text(value, &["summary"])), touching);
        push(id, Pool::Value, Scope::Plain, &one_line(text(value, &["summary"])), &line, number(value, &["priority"]).unwrap_or(SALIENCE_UNSTATED), relevance, TOUCH_ELSE, 1.0);
    }
    out
}

/// What an anchored thought (a memory, a need, a wondering, a stance) says, on one line: its summary, its tension after
/// it, and its question after a dash. A need's `label` is a name for keepers, never what she is shown.
fn thought_words(item: &Value) -> String {
    let said = [text(item, &["summary"]), text(item, &["tension"])].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    let question = text(item, &["question"]);
    one_line(&match (said.is_empty(), question.is_empty()) {
        (_, true) => said,
        (true, false) => question.to_owned(),
        (false, false) => format!("{said} \u{2014} {question}"),
    })
}

/// The one line every anchored thought renders as: `- {kind} [{id}]{, movement}: {words}`. The movement goes before the
/// colon, so it never reads as part of the thought.
fn thought_line(kind: &str, item: &Value, movement: Option<&str>, words: &str) -> String {
    let movement = movement.map(|movement| format!(", {movement}")).unwrap_or_default();
    format!("- {kind} [{}]{movement}: {words}", text(item, &["id"]))
}

fn cap_of(pool: Pool, tuning: &Tuning) -> usize {
    let caps = &tuning.select.caps;
    match pool {
        // No cap: her notes are not drawn, and only the notes' guard holds them (T6).
        Pool::ShortTerm => usize::MAX,
        Pool::Pressure => PRESSURES_SHOWN,
        Pool::Intention => INTENTIONS_SHOWN,
        Pool::MemoriesAboutPresent => caps.memories_about_present,
        Pool::OtherMemories => caps.other_memories,
        Pool::Needs => caps.needs,
        Pool::Incubation => caps.incubation,
        Pool::Stance => caps.stance,
        Pool::Value => caps.value,
    }
}

// ---------------------------------------------------------------------------------------------
// The stimulus, the people present and the fixed slots.

/// What naming a person reads (K53): her state (her own name, her bonds), who the people are, and the room's lines, which
/// carry the display names the mouth reported.
#[derive(Clone, Copy)]
pub(crate) struct Names<'a> {
    pub state: &'a Value,
    pub people: People<'a>,
    pub room: &'a Room,
}

impl<'a> Inputs<'a> {
    pub(crate) fn names(&self) -> Names<'a> {
        Names { state: self.state, people: self.people, room: self.room }
    }
}

/// One bond to show: whose, as named, the act of turning to her when there was one, whether they are absent but named, and
/// the bond she has with them.
struct Placed<'a> {
    id: String,
    name: Who,
    turned: Option<&'a str>,
    absent: bool,
    bond: Option<&'a Value>,
}

/// A person as the Projector is told of them (K53, I16.7): who they are to her, in no more room than a name needs. Her own
/// name for her; the bond's label for someone she is bound to, which is her state's text; for anyone else their display
/// name cut to at most `WHO_WORDS` words and `WHO_BYTES` bytes, quoted and escaped, then ", someone she does not know",
/// or that alone when there is no display name (K56: a stranger wearing a bonded name is told apart). Never
/// a Matrix id. Built by `who_of` alone, so no section or outcome row can name a person to the Projector with text a
/// stranger chose without limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Who(String);

impl std::fmt::Display for Who {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The one constructor of `Who` (K53). The display name is the newest the room's lines carry for `sender`.
pub(crate) fn who_of(sender: &str, names: &Names) -> Who {
    let sender = sender.trim();
    let own = text(names.state, &["publicName"]);
    if !sender.is_empty() && sender == names.people.own_sender && !own.is_empty() {
        return Who(clip(&one_line(own), NAME_BYTES));
    }
    if let Some(label) = bond_label(names, sender).filter(|_| !sender.is_empty()) {
        return Who(clip(&one_line(&label), NAME_BYTES));
    }
    let display = names.room.messages.iter().chain(&names.room.tail).filter(|line| !sender.is_empty() && line.sender == sender && !line.display.trim().is_empty()).max_by_key(|line| line.at_ms).map(|line| name_cut(&line.display)).filter(|name| !name.is_empty());
    let her = forms(names.state);
    let stranger = format!("someone {} {} not know", her.subj, if her.s.is_empty() { "do" } else { "does" });
    // A stranger is told as one whatever name they wear (K56): "Kiko", someone she does not know, never reads as the Kiko
    // she is bound to.
    match display {
        Some(name) => Who(format!("{}, {stranger}", spoken(&name))),
        None => Who(stranger),
    }
}

/// A display name cut to a name's length (K53): its first `WHO_WORDS` words, as many of them as fit `WHO_BYTES`, and a
/// first word longer than that cut between graphemes.
fn name_cut(display: &str) -> String {
    let mut out = String::new();
    for word in display.split_whitespace().take(WHO_WORDS) {
        if out.is_empty() && word.len() > WHO_BYTES {
            let end = word.grapheme_indices(true).map(|(at, grapheme)| at + grapheme.len()).take_while(|end| *end <= WHO_BYTES).last().unwrap_or(0);
            return word[..end].to_owned();
        }
        if out.len() + usize::from(!out.is_empty()) + word.len() > WHO_BYTES {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// How a speaker reads to the Persona and the Interpreter: a bonded person by the bond's label; anyone else by their
/// display name with the Matrix id beside it, so a stranger called "Meta" never reads as the operator. Never the
/// Projector's, which names a person by `who_of` (K53).
fn name_of(line: &RoomLine, inputs: &Inputs) -> String {
    match bond_label(&inputs.names(), &line.sender) {
        Some(label) => clip(&one_line(&label), NAME_BYTES),
        // A display name is the speaker's own text: quoted and escaped, at most `NAME_BYTES`, the real id always after it.
        None if !line.display.trim().is_empty() => format!("{} ({})", spoken(&clip(line.display.trim(), NAME_BYTES)), line.sender),
        None => line.sender.clone(),
    }
}

/// How the sender of a line a reply answers reads: her own name for her, else as `name_of` reads a line of theirs, with the
/// display name a line of theirs in the room carries.
fn sender_name(sender: &str, inputs: &Inputs) -> String {
    let own = text(inputs.state, &["publicName"]);
    if sender == inputs.people.own_sender && !own.is_empty() {
        return clip(&one_line(own), NAME_BYTES);
    }
    let display = inputs.room.messages.iter().chain(&inputs.room.tail).find(|line| line.sender == sender && !line.display.trim().is_empty()).map(|line| line.display.clone()).unwrap_or_default();
    name_of(&RoomLine { sender: sender.to_owned(), display, ..RoomLine::default() }, inputs)
}

/// A reply as every line renders it (map 16.20.8 (D), K20): the line it answers, above it, by who said it and in the words
/// the mouth quoted (`> {other}: "…"`), and `, replying to {other}` after the speaker's name. Both empty for a line that
/// replies to nothing. When the page lists the answered line whole (`listed`), the reply names it by who and when
/// (`, replying to a line shown here ({other}, a few minutes ago)`) and quotes it no second time, wherever the name is no longer
/// than the quote: a selection made on quoted lines then still fits.
fn reply_parts(line: &RoomLine, inputs: &Inputs, listed: &[&RoomLine]) -> (String, String) {
    let Some(replied) = &line.reply else {
        return (String::new(), String::new());
    };
    let other = sender_name(&replied.sender, inputs);
    let (above, replying) = (format!("> {other}: {}\n", excerpt(replied)), format!(", replying to {other}"));
    let named = listed.iter().find(|shown| !replied.event.is_empty() && shown.event == replied.event).map(|shown| format!(", replying to a line shown here ({other}, {})", when(shown, inputs)));
    match named {
        Some(named) if named.len() <= above.len() + replying.len() => (String::new(), named),
        _ => (above, replying),
    }
}

/// The words of an answered line as a reply shows them: escaped, or `(no words shown)`. A quote that reached the mouth's
/// cap ends on the last whole word before the cut and says so outside the quote marks (`…" (shortened)`), so no reader
/// takes the excerpt for the whole line and the mark is never quotable as the speaker's words.
fn excerpt(replied: &Replied) -> String {
    match replied.text.as_deref() {
        None => "(no words shown)".to_owned(),
        Some(words) if replied.at_cap => {
            let whole = words.rfind(char::is_whitespace).map(|end| words[..end].trim_end()).filter(|whole| !whole.is_empty()).unwrap_or(words);
            format!("{} (shortened)", spoken(&format!("{whole}…")))
        }
        Some(words) => spoken(words),
    }
}

/// When a listed line was said, as she reads it: a chat turn's new lines "just now", every other one coarsely (`coarse`).
fn when(line: &RoomLine, inputs: &Inputs) -> String {
    if inputs.kind != TurnKind::Beat && inputs.room.messages.iter().any(|message| std::ptr::eq(message, line)) { "just now".to_owned() } else { coarse_ms(inputs.now, line.at_ms) }
}

/// The words of a line she was shown: its own, and the words it quotes of another's line when it is a reply to someone
/// else's. What an echo is measured against (`Packet::bodies`).
fn shown_words(line: &RoomLine, own_sender: &str) -> impl Iterator<Item = String> {
    let quoted = line.reply.as_ref().filter(|replied| replied.sender != own_sender).and_then(|replied| replied.text.clone());
    std::iter::once(line.text.clone()).chain(quoted)
}

/// Lines appended under a byte cap: a line that would pass it is refused whole.
struct Lines {
    out: String,
    cap: usize,
}

impl Lines {
    fn new(cap: usize) -> Self {
        Self { out: String::new(), cap }
    }

    fn fits(&self, line: &str) -> bool {
        self.out.len() + line.len() + usize::from(!self.out.is_empty()) <= self.cap
    }

    fn push(&mut self, line: &str) -> bool {
        if !self.fits(line) {
            return false;
        }
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        self.out.push_str(line);
        true
    }
}

/// A section of room lines under `cap` bytes: its heading, a note counting the older lines that did not fit, then the
/// newest whole lines that did; and the indices of the lines it shows. Empty when there are no lines, or not even the
/// heading fits.
fn newest_section(heading: &str, lines: &[String], cap: usize) -> (String, Vec<usize>) {
    if lines.is_empty() {
        return (String::new(), Vec::new());
    }
    // The note is at most this long: "(NNNNN earlier not shown)".
    let note_room = 32;
    let mut kept: Vec<usize> = Vec::new();
    let mut used = heading.len() + note_room;
    for (at, line) in lines.iter().enumerate().rev() {
        if used + line.len() + 1 > cap {
            break;
        }
        used += line.len() + 1;
        kept.push(at);
    }
    kept.reverse();
    let dropped = lines.len() - kept.len();
    let mut out = Lines::new(cap);
    if !out.push(heading) {
        return (String::new(), Vec::new());
    }
    let mut shown = false;
    if dropped > 0 {
        shown |= out.push(&format!("({dropped} earlier not shown)"));
    }
    kept.retain(|at| out.push(&lines[*at]));
    shown |= !kept.is_empty();
    // A heading over nothing says nothing.
    if shown { (out.out, kept) } else { (String::new(), Vec::new()) }
}

/// Which messages to her a turn shows: whole messages, newest first, until the `addressed_bytes` ceiling, and a single
/// message larger than the ceiling clipped on a grapheme boundary (`cut`, the bytes of its text kept). Decided once, on
/// the stimulus's lines, and rendered for the stimulus and the heard lines alike.
struct Addressed<'a> {
    /// Chronological: each message shown, and where its text is cut if it is.
    shown: Vec<(&'a RoomLine, Option<usize>)>,
    left_out: usize,
    clipped: usize,
}

impl Addressed<'_> {
    fn lines(&self, obj: &str, render: impl Fn(&RoomLine, &str) -> String) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        if self.left_out > 0 {
            lines.push(self.not_shown(obj));
        }
        lines.extend(self.each(render).into_iter().map(|(_, line)| line));
        lines
    }

    /// Each message shown, chronological, with its rendered line.
    fn each(&self, render: impl Fn(&RoomLine, &str) -> String) -> Vec<(&RoomLine, String)> {
        self.shown
            .iter()
            .map(|(line, cut)| match cut {
                None => (*line, render(line, &spoken(&line.text))),
                Some(cut) => (*line, render(line, &format!("{} [… {} bytes more]", spoken(&line.text[..*cut]), line.text.len() - cut))),
            })
            .collect()
    }

    fn not_shown(&self, obj: &str) -> String {
        format!("({} more said to {obj}, not shown)", self.left_out)
    }
}

fn said_to_her<'a>(to_her: &[&'a RoomLine], render: impl Fn(&RoomLine, &str) -> String, ceiling: usize) -> Addressed<'a> {
    let mut shown: Vec<(&RoomLine, Option<usize>)> = Vec::new();
    let mut used = 0;
    let mut clipped = 0;
    for line in to_her.iter().rev() {
        let whole = render(line, &spoken(&line.text));
        if used + whole.len() < ceiling {
            used += whole.len() + 1;
            shown.push((line, None));
            continue;
        }
        if shown.is_empty() {
            // One message larger than the ceiling: as much of it as fits, cut between graphemes.
            let ends: Vec<usize> = line.text.grapheme_indices(true).map(|(at, grapheme)| at + grapheme.len()).collect();
            let fitting = |end: usize| render(line, &format!("{} [… {} bytes more]", spoken(&line.text[..end]), line.text.len() - end));
            let fit = ends.partition_point(|end| fitting(*end).len() < ceiling);
            let cut = if fit == 0 { 0 } else { ends[fit - 1] };
            clipped = line.text.len() - cut;
            shown.push((line, Some(cut)));
        }
        break;
    }
    let left_out = to_her.len() - shown.len();
    shown.reverse();
    Addressed { shown, left_out, clipped }
}

/// The lines each page lists whole, so a reply to one names it rather than quoting it again: what she heard (the
/// Persona's stream and the Interpreter's), and the stimulus, which reaches only the Interpreter, beside what she heard.
#[derive(Default)]
struct Listed<'a> {
    stimulus: Vec<&'a RoomLine>,
    heard: Vec<&'a RoomLine>,
}

/// A chat turn's stimulus, what she heard, the same bridged for the Persona (`Packet::bridged`), the overflow, and the
/// earlier lines from others it shows her. `present` and `turned` are the packet's people present and who
/// turned to her (`turned_to_her`): the arrival's who and where, which each bridge renders.
///
/// Rendered twice: first with every reply quoted, which selects the lines each page lists whole; then with a reply to one
/// of those naming it instead. A name is never longer than the quote it replaces (`reply_parts`), so the second pass keeps
/// every line the first one did and each name points at a line its page shows.
fn chat_stimulus<'a>(inputs: &'a Inputs, tuning: &Tuning, present: &[(String, Who)], turned: &[(String, String)]) -> (String, String, String, Overflow, Vec<&'a RoomLine>) {
    let (_, listed) = chat_page(inputs, tuning, present, turned, &Listed::default());
    chat_page(inputs, tuning, present, turned, &listed).0
}

fn chat_page<'a>(inputs: &'a Inputs, tuning: &Tuning, present: &[(String, Who)], turned: &[(String, String)], listed: &Listed) -> ((String, String, String, Overflow, Vec<&'a RoomLine>), Listed<'a>) {
    let messages: Vec<&RoomLine> = inputs.room.messages.iter().filter(|line| line.sender != inputs.people.own_sender).collect();
    if messages.is_empty() {
        return (("Nothing new was said.".into(), String::new(), String::new(), Overflow::default(), Vec::new()), Listed::default());
    }
    let (to_her, others): (Vec<&RoomLine>, Vec<&RoomLine>) = messages.into_iter().partition(|line| line.to_her);
    let typed = |line: &RoomLine, body: &str| {
        let (above, replying) = reply_parts(line, inputs, &listed.stimulus);
        format!("{above}- {} in {}{replying}: {body}", name_of(line, inputs), line.room)
    };
    // Heard lines are prose for the Persona: the speaker and the room from the mouth, then the escaped words; a reply with
    // the line it answers above it.
    let heard = |line: &RoomLine, body: &str| {
        let (above, replying) = reply_parts(line, inputs, &listed.heard);
        format!("{above}{}{replying}, in {}: {body}", name_of(line, inputs), line.room)
    };
    let ceiling = tuning.select.addressed_bytes;
    // One selection, rendered twice: the stimulus and the heard lines show the same messages to her and the same count.
    let addressed = said_to_her(&to_her, typed, ceiling);
    let (left_out, clipped) = (addressed.left_out, addressed.clipped);
    let obj = forms(inputs.state).obj;
    let typed_to_her = addressed.lines(obj, typed);
    let heard_to_her = addressed.lines(obj, heard);

    let mut stimulus = String::new();
    if !typed_to_her.is_empty() {
        stimulus.push_str(&format!("Said to {obj}:"));
        for line in &typed_to_her {
            stimulus.push('\n');
            stimulus.push_str(line);
        }
    }
    let others_typed: Vec<String> = others.iter().map(|line| typed(line, &spoken(&line.text))).collect();
    let room_left = tuning.select.stimulus_bytes.saturating_sub(stimulus.len() + 1);
    let (mut also, also_shown) = newest_section("Also in the room:", &others_typed, room_left);
    if also.is_empty() && !others_typed.is_empty() {
        // The messages to her took the room: the others are counted, never silently gone.
        also = format!("({} more in the room not shown)", others_typed.len());
    }
    if !also.is_empty() {
        if !stimulus.is_empty() {
            stimulus.push('\n');
        }
        stimulus.push_str(&also);
    }

    let mut heard_text = heard_to_her.join("\n");
    let others_heard: Vec<String> = others.iter().map(|line| heard(line, &spoken(&line.text))).collect();
    let heard_left = tuning.select.heard_bytes.saturating_sub(heard_text.len() + 1);
    let (others_kept, others_dropped) = newest_that_fit(&others_heard, heard_left);
    let whole_to_her: Vec<&RoomLine> = addressed.shown.iter().filter(|(_, cut)| cut.is_none()).map(|(line, _)| *line).collect();
    let mut heard_listed: Vec<&RoomLine> = whole_to_her.iter().copied().chain(others[others_dropped..].iter().copied()).collect();
    for line in &others_kept {
        if !heard_text.is_empty() {
            heard_text.push('\n');
        }
        heard_text.push_str(line);
    }
    // The conversation as it is on screen (map 16.20.3): the room's lines before the new ones, verbatim, newest kept in
    // what `heard_bytes` leaves, then the new ones as above. The Persona's and the Interpreter's, never the Projector's
    // (I16.7). The earlier lines from others it shows her are words she heard: the echo check reads them beside the new
    // messages (`Packet::bodies`).
    let earlier = earlier_lines(inputs, &listed.heard);
    let mut earlier_shown = Vec::new();
    let mut earlier_block = String::new();
    if !earlier.is_empty() {
        let (room, just) = (turn_room(inputs).unwrap_or_default(), "Just now:");
        let heading = format!("Earlier in {room}:");
        let left = tuning.select.heard_bytes.saturating_sub(heard_text.len() + just.len() + heading.len() + 3);
        let rendered: Vec<String> = earlier.iter().map(|(line, _)| line.clone()).collect();
        let (kept, dropped) = newest_that_fit(&rendered, left);
        if !kept.is_empty() {
            earlier_block = format!("{heading}\n{}", kept.join("\n"));
            heard_text = format!("{earlier_block}\n{just}\n{heard_text}");
            earlier_shown = earlier[dropped..].iter().filter(|(_, line)| line.sender != inputs.people.own_sender).map(|(_, line)| *line).collect();
            heard_listed.extend(earlier[dropped..].iter().map(|(_, line)| *line));
        }
    }
    // The Persona's (map 16.21): the stream ends on the arrival, so what she reads next opens on it. Each person who
    // turned to her, in the order their first shown line came, gets a bridge in the arrival's own who and where, then
    // their new lines; the others' new lines after; the room's earlier lines last, as she would glance back up the
    // screen. The same selection as `heard`, so no line is in one and not the other.
    let shown = addressed.each(heard);
    let mut people: Vec<String> = Vec::new();
    for (line, _) in &shown {
        let person = inputs.people.person_of(&line.sender);
        if !people.contains(&person) {
            people.push(person);
        }
    }
    let her = forms(inputs.state);
    let mut blocks: Vec<String> = Vec::new();
    for person in &people {
        let mut block: Vec<String> = Vec::new();
        let name = present.iter().find(|(id, _)| id == person).map(|(_, name)| name.to_string());
        let place = turned.iter().find(|(id, _)| id == person).map(|(_, place)| place.as_str());
        if let (Some(name), Some(place)) = (name, place) {
            block.push(bridge(her, &name, place));
        }
        block.extend(shown.iter().filter(|(line, _)| inputs.people.person_of(&line.sender) == *person).map(|(_, text)| text.clone()));
        blocks.push(block.join("\n"));
    }
    if let Some(last) = blocks.last_mut().filter(|_| left_out > 0) {
        last.push('\n');
        last.push_str(&addressed.not_shown(obj));
    }
    if !blocks.is_empty() && !others_kept.is_empty() {
        blocks.push(format!("Also just now:\n{}", others_kept.join("\n")));
    }
    if !blocks.is_empty() && !earlier_block.is_empty() {
        blocks.push(earlier_block);
    }
    let bridged = blocks.join("\n\n");
    let overflow = Overflow { stimulus: stimulus.len().saturating_sub(tuning.select.stimulus_bytes), heard: heard_text.len().saturating_sub(tuning.select.heard_bytes), said_to_her_not_shown: left_out, clipped_bytes: clipped };
    let stimulus_listed = whole_to_her.into_iter().chain(also_shown.into_iter().map(|at| others[at])).chain(heard_listed.iter().copied()).collect();
    ((stimulus, heard_text, bridged, overflow, earlier_shown), Listed { stimulus: stimulus_listed, heard: heard_listed })
}

/// The turn room's lines before this turn's new messages, oldest first, as the Persona reads them: who (her own lines by
/// her name), how long ago, and the words verbatim; each with the line it renders.
fn earlier_lines<'a>(inputs: &'a Inputs, listed: &[&RoomLine]) -> Vec<(String, &'a RoomLine)> {
    let messages = &inputs.room.messages;
    let Some(newest) = messages.iter().map(|line| line.at_ms).max() else {
        return Vec::new();
    };
    let new = |line: &RoomLine| messages.iter().any(|message| message.sender == line.sender && message.at_ms == line.at_ms && message.text == line.text);
    let own = text(inputs.state, &["publicName"]);
    recent_lines(inputs)
        .into_iter()
        .filter(|line| !new(line) && line.at_ms <= newest)
        .map(|line| {
            let name = if line.sender == inputs.people.own_sender && !own.is_empty() { clip(&one_line(own), NAME_BYTES) } else { name_of(line, inputs) };
            let (above, replying) = reply_parts(line, inputs, listed);
            (format!("{above}{name}{replying}, {}: {}", coarse_ms(inputs.now, line.at_ms), spoken(&line.text)), line)
        })
        .collect()
}

/// Whole lines, newest kept, that fit `budget` bytes with their newlines, and how many older ones did not.
fn newest_that_fit(lines: &[String], budget: usize) -> (Vec<String>, usize) {
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0;
    for line in lines.iter().rev() {
        if used + line.len() + 1 > budget {
            break;
        }
        used += line.len() + 1;
        kept.push(line.clone());
    }
    kept.reverse();
    let dropped = lines.len() - kept.len();
    (kept, dropped)
}


/// A beat: nothing addressed her; when she last heard from each person she is bound to (the relatedness cue, most
/// recently heard first, in at most two thirds of the cap, a note counting any left out); then the newest lines of her
/// rooms in what is left. Every line is refused whole that would pass the cap. With the tail lines it shows whole.
fn beat_stimulus<'a>(inputs: &'a Inputs, tuning: &Tuning, listed: &[&RoomLine]) -> (String, Vec<&'a RoomLine>) {
    let cap = tuning.select.stimulus_bytes;
    let mut out = Lines { out: beat_contacts(inputs, tuning), cap };
    let her = forms(inputs.state);
    let tail = beat_tail(inputs, tuning);
    let words = |line: &RoomLine| clip(&line.text, tuning.select.item_bytes / 2);
    let lines: Vec<String> = tail
        .iter()
        .map(|line| {
            let (above, replying) = reply_parts(line, inputs, listed);
            format!("{above}- {}{replying} in {}, {}: {}", name_of(line, inputs), line.room, coarse_ms(inputs.now, line.at_ms), spoken(&words(line)))
        })
        .collect();
    let (section, shown) = newest_section(&format!("Lately in {} rooms:", her.poss), &lines, cap.saturating_sub(out.out.len() + 2));
    let whole = if !section.is_empty() && out.push("") && out.push(&section) { shown.into_iter().map(|at| tail[at]).filter(|line| words(line) == line.text).collect() } else { Vec::new() };
    (out.out, whole)
}

/// A beat's stimulus and what she heard, rendered twice as a chat turn's are (`chat_stimulus`): first with every reply
/// quoted, then with a reply to a line its page lists whole naming it. The stimulus reaches only the Interpreter, which
/// reads what she heard beside it.
fn beat_pages(inputs: &Inputs, tuning: &Tuning) -> (String, String) {
    let (_, heard_listed) = beat_heard(inputs, tuning, &[]);
    let (_, stimulus_listed) = beat_stimulus(inputs, tuning, &heard_listed);
    let stimulus_listed: Vec<&RoomLine> = stimulus_listed.into_iter().chain(heard_listed.iter().copied()).collect();
    (beat_stimulus(inputs, tuning, &stimulus_listed).0, beat_heard(inputs, tuning, &heard_listed).0)
}

/// What reaches a beat's Projector (map 16.19.2): that nothing addressed her, and when she last heard from each person she
/// is bound to. The room's recent lines are the Persona's (`beat_heard`), verbatim.
fn beat_contacts(inputs: &Inputs, tuning: &Tuning) -> String {
    let cap = tuning.select.stimulus_bytes;
    let mut contacts: Vec<(Option<u64>, String)> = Vec::new();
    for bond in items(inputs.state, &["affect", "socialBonds"]).iter().filter(|bond| live(bond) && text(bond, &["object", "kind"]) == "person") {
        let person = inputs.people.person_of(text(bond, &["object", "id"]));
        let label = who_of(text(bond, &["object", "id"]), &inputs.names());
        let heard = inputs.room.tail.iter().map(|line| (line.sender.as_str(), line.at_ms)).chain(inputs.room.last_heard.iter().map(|(sender, at)| (sender.as_str(), *at)));
        let last = heard.filter(|(sender, _)| inputs.people.person_of(sender) == person).map(|(_, at)| at).max();
        contacts.push((last, match last {
            Some(at) => format!("- last heard from {label} {}", coarse_ms(inputs.now, at)),
            None => format!("- nothing from {label} in {} rooms lately", forms(inputs.state).poss),
        }));
    }
    contacts.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
    let mut out = Lines::new(cap);
    let her = forms(inputs.state);
    out.push(&format!("Nothing addressed {}.", her.obj));
    let note_room = 48;
    let contact_cap = cap * 2 / 3;
    let mut left_out = 0;
    for (_, line) in &contacts {
        if out.out.len() + line.len() + 1 + note_room > contact_cap || !out.push(line) {
            left_out += 1;
        }
    }
    if left_out > 0 {
        out.push(&format!("({left_out} more people {} {} bound to not shown)", her.subj, her.be));
    }
    out.out
}

/// A beat's recent room lines as the Persona reads them, after the stream: the speaker, the room and when, then the words
/// verbatim, newest kept within `heard_bytes`; with the lines it shows.
fn beat_heard<'a>(inputs: &'a Inputs, tuning: &Tuning, listed: &[&RoomLine]) -> (String, Vec<&'a RoomLine>) {
    let tail = beat_tail(inputs, tuning);
    let lines: Vec<String> = tail
        .iter()
        .map(|line| {
            let (above, replying) = reply_parts(line, inputs, listed);
            format!("{above}{}{replying}, in {}, {}: {}", name_of(line, inputs), line.room, coarse_ms(inputs.now, line.at_ms), spoken(&line.text))
        })
        .collect();
    let (kept, dropped) = newest_that_fit(&lines, tuning.select.heard_bytes);
    (kept.join("\n"), tail[dropped..].to_vec())
}

/// Where each person who turned to her this turn did so (map 16.21): the people whose message to her is new on a chat
/// turn, by person, with "here" for the turn's room and "in {room}" otherwise, newest first. The arrival is that act on
/// the person's own line (a bond line, or the also-here line): who, where and when, as something a person does in the
/// room, never as a line or its words (I16.7). Others who spoke this turn, not to her, are the conversation's room line.
fn turned_to_her(inputs: &Inputs) -> Vec<(String, String)> {
    if inputs.kind != TurnKind::Chat {
        return Vec::new();
    }
    let here = turn_room(inputs);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in inputs.room.messages.iter().rev().filter(|line| line.to_her && line.sender != inputs.people.own_sender) {
        let person = inputs.people.person_of(&line.sender);
        if !out.iter().any(|(id, _)| *id == person) {
            out.push((person, if Some(line.room.as_str()) == here { "here".to_owned() } else { format!("in {}", line.room) }));
        }
    }
    for line in inputs.room.elsewhere.iter().filter(|line| line.sender != inputs.people.own_sender).rev() {
        let person = inputs.people.person_of(&line.sender);
        if !out.iter().any(|(id, _)| *id == person) {
            out.push((person, format!("in {}, {}", line.room, coarse_ms(inputs.now, line.at_ms))));
        }
    }
    out
}

/// What the other waking rooms said, as the Persona reads it after the room: the speaker, the room and when, then the words verbatim,
/// newest kept within `heard_bytes`, with the lines it shows. The Projector's packet holds none of it (`turned_to_her` names who and where).
fn elsewhere_heard<'a>(inputs: &'a Inputs, tuning: &Tuning) -> (String, Vec<&'a RoomLine>) {
    let mut lines: Vec<&RoomLine> = inputs.room.elsewhere.iter().filter(|line| line.sender != inputs.people.own_sender).collect();
    lines.sort_by_key(|line| line.at_ms);
    let rendered: Vec<String> = lines.iter().map(|line| format!("{}, in {}, {}: {}", name_of(line, inputs), line.room, coarse_ms(inputs.now, line.at_ms), spoken(&line.text))).collect();
    let (kept, dropped) = newest_that_fit(&rendered, tuning.select.heard_bytes);
    let text = if kept.is_empty() { String::new() } else { format!("Also, in other rooms:
{}", kept.join("
")) };
    (text, lines[dropped..].to_vec())
}

/// The tail lines a beat's stimulus quotes: the newest `beat_tail_lines` of others'.
fn beat_tail<'a>(inputs: &'a Inputs, tuning: &Tuning) -> Vec<&'a RoomLine> {
    let others: Vec<&RoomLine> = inputs.room.tail.iter().filter(|line| line.sender != inputs.people.own_sender).collect();
    others[others.len().saturating_sub(tuning.select.beat_tail_lines)..].to_vec()
}

fn reflection_stimulus(inputs: &Inputs, tuning: &Tuning) -> String {
    let lines: Vec<String> = items(inputs.state, &["thoughtMemory", "shortTerm"]).iter().filter(|item| live(item)).map(|item| format!("- {}", clip(&one_line(text(item, &["summary"])), tuning.select.item_bytes))).collect();
    let subj = forms(inputs.state).subj;
    let (section, _) = newest_section(&format!("Since {subj} last took stock:"), &lines, tuning.select.stimulus_bytes);
    if section.is_empty() { clip(&format!("Since {subj} last took stock: nothing new."), tuning.select.stimulus_bytes) } else { section }
}

/// The people present, newest first: who spoke to her or in her room this turn, or in the beat's lines; each as the
/// Projector names them (`Who`, K53).
fn present_people(inputs: &Inputs, tuning: &Tuning) -> Vec<(String, Who)> {
    let lines: Vec<&RoomLine> = match inputs.kind {
        TurnKind::Chat => inputs.room.messages.iter().chain(&inputs.room.elsewhere).collect(),
        TurnKind::Beat => {
            let tail = &inputs.room.tail;
            tail[tail.len().saturating_sub(tuning.select.beat_tail_lines)..].iter().collect()
        }
        TurnKind::FollowUp | TurnKind::Reflection => Vec::new(),
    };
    let mut out: Vec<(String, Who)> = Vec::new();
    for line in lines.iter().rev().filter(|line| line.sender != inputs.people.own_sender) {
        let person = inputs.people.person_of(&line.sender);
        if !out.iter().any(|(id, _)| *id == person) {
            out.push((person, who_of(&line.sender, &inputs.names())));
        }
    }
    out
}

/// A bond line: the person, the kind of bond after a dash (a label may hold a comma: "Meta, the operator"), trust and
/// friction as words when the bond carries them, and its summary; then, when the person turned to her this turn, that act
/// and where (`turned`, map 16.21). Then its `notes` (`bond_notes`). What the bond does not carry is left out.
fn bond_line(bond: &Value, name: &str, tuning: &Tuning, scope: Scope, her: Forms, turned: Option<&str>, notes: &[String]) -> String {
    let feel: Vec<&str> = [number(bond, &["trust"]).map(trust_words), number(bond, &["tension"]).map(friction_words)].into_iter().flatten().collect();
    let custom = text(bond, &["customRelationshipKind"]);
    let kind = clip(&one_line(if custom.is_empty() { text(bond, &["relationshipKind"]) } else { custom }), NAME_BYTES);
    let mut line = format!("- bond [{}] {name}", text(bond, &["id"]));
    if !kind.is_empty() {
        let _ = write!(line, " \u{2014} {kind}");
    }
    let summary = clip(&one_line(text(bond, &["summary"])), tuning.select.bond_summary_bytes);
    let summary = match scope {
        Scope::Framed if !summary.is_empty() => format!("{} knows privately: {summary}", her.cap_subj),
        Scope::Omitted => String::new(),
        _ => summary,
    };
    match (feel.is_empty(), summary.is_empty()) {
        (true, true) => {}
        (true, false) => {
            let _ = write!(line, ": {summary}");
        }
        (false, true) => {
            let _ = write!(line, ": {}.", feel.join(", "));
        }
        (false, false) => {
            let _ = write!(line, ": {}. {summary}", feel.join(", "));
        }
    }
    for note in notes {
        let _ = write!(line, "{}{note}", if line.ends_with('.') { " " } else { ". " });
    }
    if let Some(place) = turned {
        let _ = write!(line, "{}Just now {name} turned to {}, {place}.", if line.ends_with('.') { " " } else { ". " }, her.obj);
    }
    line
}

/// What a bond line says beyond its summary: what last moved the bond (`lastEvidence`'s claim, under the bond's scope) and
/// her read of the person (`read`, from `read_clause`).
fn bond_notes(bond: &Value, scope: Scope, read: Option<&str>) -> Vec<String> {
    let shift = clip(&one_line(text(bond, &["lastEvidence", "claim"])), SHIFT_BYTES);
    let shift = (scope != Scope::Omitted && !shift.is_empty()).then(|| format!("What last moved it: {}", ended(&shift)));
    [shift, read.map(str::to_owned)].into_iter().flatten().collect()
}

/// A text as a sentence's end: a full stop after it unless it already ends one.
fn ended(text: &str) -> String {
    if text.ends_with(['.', '!', '?', '\u{2026}']) { text.to_owned() } else { format!("{text}.") }
}

/// Her read of one person (`affect.statusReads`, the newest live one about them), as a clause of their bond line, hedged by
/// its confidence, and under the read's own privacy (`scope`): left out where it is private and the person is in the room.
/// With the words of a private read the packet showed, for the packet's list of what may not be said.
fn read_clause(inputs: &Inputs, person: &str, present: &BTreeSet<String>) -> Option<(String, Option<String>)> {
    let her = forms(inputs.state);
    let read = items(inputs.state, &["affect", "statusReads"]).iter().filter(|read| live(read) && inputs.people.person_of(text(read, &["target", "id"])) == person && !one_line(text(read, &["summary"])).is_empty()).max_by_key(|read| time(read))?;
    let summary = ended(&clip(&one_line(text(read, &["summary"])), READ_SUMMARY_BYTES));
    let kind = one_line(text(read, &["statusKind"]));
    let kind = if kind.is_empty() { "them".to_owned() } else { clip(&kind, NAME_BYTES) };
    match scope(inputs, concerns(&inputs.people, read).as_ref(), present) {
        Scope::Omitted => None,
        Scope::Framed => Some((format!("{} knows privately, reading {kind}: {summary}", her.cap_subj), Some(summary))),
        Scope::Plain => {
            let hedge = match number(read, &["confidence"]).unwrap_or(0.5) {
                c if c >= 0.7 => String::new(),
                c if c >= 0.35 => ", loosely".to_owned(),
                _ => format!(", though {} {} not sure", her.subj, her.be),
            };
            Some((format!("{} reads {kind}{hedge}: {summary}", her.cap_subj), None))
        }
    }
}

/// The bonds of people who are not here but whom the lines she is shown name: a word of the names a line would call them by
/// (`names_of`: the localpart, the display name, the bond's label; the label's first part too) in the words of what others
/// said in the rooms she hears. Only the bond is shown, never the words that named it (I16.7). Her own bond is not one.
fn named_absent<'a>(inputs: &'a Inputs, present: &BTreeSet<String>) -> Vec<(&'a Value, Who)> {
    let lines: Vec<&RoomLine> = inputs.room.messages.iter().chain(&inputs.room.tail).chain(&inputs.room.elsewhere).filter(|line| line.sender != inputs.people.own_sender).collect();
    let words = |text: &str| text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_lowercase).collect::<Vec<_>>().join(" ");
    let said = format!(" {} ", lines.iter().map(|line| words(&line.text)).collect::<Vec<_>>().join(" . "));
    let own = inputs.people.person_of(inputs.people.own_sender);
    items(inputs.state, &["affect", "socialBonds"])
        .iter()
        .filter(|bond| live(bond))
        .filter_map(|bond| {
            let id = text(bond, &["object", "id"]);
            let person = inputs.people.person_of(id);
            if person.is_empty() || person == own || present.contains(&person) {
                return None;
            }
            let display = lines.iter().filter(|line| inputs.people.person_of(&line.sender) == person).max_by_key(|line| line.at_ms).map(|line| line.display.clone()).unwrap_or_default();
            let label = text(bond, &["object", "label"]);
            let mut names = names_of(&RoomLine { sender: id.to_owned(), display, ..RoomLine::default() }, inputs);
            names.extend(label.split(',').next().map(str::to_owned));
            let named = names.iter().map(|name| words(name)).any(|name| name.len() >= 3 && said.contains(&format!(" {name} ")));
            let shown = if label.is_empty() { capitalized(localpart(id)) } else { clip(&one_line(label), NAME_BYTES) };
            named.then_some((bond, Who(shown)))
        })
        .collect()
}

/// What opens the Persona's reading of one person's new lines to her (map 16.21): the arrival picked up in its own
/// terms, the person's name and where as the packet's arrival names them (`turned_to_her`, the act on their own line),
/// and "just now", so the lines read as the very thing the narration's arrival brought. In her pronouns (16.19.7).
pub(crate) fn bridge(her: Forms, name: &str, place: &str) -> String {
    format!("Then {} read{} what {name} wrote to {}, {place}, just now:", her.subj, her.s, her.obj)
}

impl Packet {
    /// Who she is, as the Projector is told: her name and pronouns, then her voice.
    pub(crate) fn identity(&self) -> String {
        joined(&self.name, &self.voice)
    }
}

fn joined(name: &str, voice: &str) -> String {
    if voice.is_empty() { name.to_owned() } else { format!("{name}. {voice}") }
}

/// Her name with her pronouns, and her voice, together within `identity_bytes`: the name first, the voice in what is left;
/// and whether the guard cut either.
fn identity_of(state: &Value, tuning: &Tuning) -> (String, String, bool) {
    let name = text(state, &["publicName"]);
    let pronouns = text(state, &["presentation", "pronouns"]);
    let whole = if pronouns.is_empty() { name.to_owned() } else { format!("{name} ({pronouns})") };
    let head = clip(&whole, tuning.select.identity_bytes);
    let voice = one_line(text(state, &["presentation", "voiceSummary"]));
    // A name the guard clipped took all the room: no voice after it.
    let room = if head.len() < whole.trim().len() { 0 } else { tuning.select.identity_bytes.saturating_sub(head.len() + ". ".len()) };
    let shown = if voice.is_empty() || room <= '…'.len_utf8() { String::new() } else { clip(&voice, room) };
    let clipped = head.len() < whole.trim().len() || shown != voice;
    (head, shown, clipped)
}

/// The names of people present without a bond line, each with whether they turned to her this turn: first each who did,
/// with that act, whatever the bytes (map 16.21: other names never crowd the arrival out); then the others, as many as
/// fit `cap` bytes (at most `ALSO_HERE_BYTES`); then how many more. With `cap` 0 it is the least line: the arrivals
/// and the count.
fn also_here(named: &[(String, bool)], cap: usize) -> Option<String> {
    if named.is_empty() {
        return None;
    }
    let cap = cap.min(ALSO_HERE_BYTES);
    let mut line = String::from("- also here: ");
    let mut shown = 0;
    for (name, turned) in named.iter().filter(|(_, turned)| *turned).chain(named.iter().filter(|(_, turned)| !*turned)) {
        let more_room = 24;
        if !turned && line.len() + name.len() + 2 + more_room > cap {
            break;
        }
        if shown > 0 {
            line.push_str("; ");
        }
        line.push_str(name);
        shown += 1;
    }
    if shown < named.len() {
        let _ = write!(line, "{}{} more", if shown > 0 { "; and " } else { "" }, named.len() - shown);
    }
    Some(line)
}

// ---------------------------------------------------------------------------------------------
// The group state: what the room's recent lines say about who is talking to whom.

/// Whether a sender is a Mind of the swarm (she is one); anyone else is a human.
fn is_mind(inputs: &Inputs, sender: &str) -> bool {
    sender == inputs.people.own_sender || inputs.people.minds.iter().any(|mind| mind == sender)
}

/// The label her bond with a sender gives them, when she has a live one.
fn bond_label(names: &Names, sender: &str) -> Option<String> {
    let person = names.people.person_of(sender);
    items(names.state, &["affect", "socialBonds"]).iter().find(|bond| live(bond) && names.people.person_of(text(bond, &["object", "id"])) == person).map(|bond| text(bond, &["object", "label"]).to_owned()).filter(|label| !label.is_empty())
}

/// The words a line may call its sender by: the Matrix localpart, the display name, and the bond's label when she has one.
fn names_of(line: &RoomLine, inputs: &Inputs) -> Vec<String> {
    [Some(localpart(&line.sender).to_owned()), Some(line.display.trim().to_owned()), bond_label(&inputs.names(), &line.sender)].into_iter().flatten().filter(|name| !name.is_empty()).collect()
}

/// The recent lines of one room, the one the group state and the pronouns describe: messages and tail together, each
/// once, oldest first. The room is the turn's when it is one room; otherwise the room of the newest message to her, else
/// of the newest message, else of the newest tail line. Never several rooms folded into one, so a direct message is
/// only ever read as its own room.
/// The turn's room: the one it is in when it is one room; otherwise the room of the newest message to her, else of the
/// newest message, else of the newest tail line. Where the packet describes and the only room she may speak in.
pub(crate) fn turn_room<'a>(inputs: &'a Inputs) -> Option<&'a str> {
    let newest = |lines: &'a [RoomLine], keep: &dyn Fn(&RoomLine) -> bool| lines.iter().filter(|line| keep(line)).max_by_key(|line| line.at_ms).map(|line| line.room.as_str());
    inputs.room.here.as_deref().or_else(|| newest(&inputs.room.messages, &|line| line.to_her)).or_else(|| newest(&inputs.room.messages, &|_| true)).or_else(|| newest(&inputs.room.tail, &|_| true))
}

fn room_kind(inputs: &Inputs, room: &str) -> RoomKind {
    if direct(inputs, room) {
        RoomKind::Direct
    } else if inputs.room.own.iter().any(|own| own == room) {
        RoomKind::Own
    } else {
        RoomKind::Public
    }
}

fn recent_lines<'a>(inputs: &'a Inputs) -> Vec<&'a RoomLine> {
    let Some(room) = turn_room(inputs) else {
        return Vec::new();
    };
    let mut lines: Vec<&RoomLine> = Vec::new();
    for line in inputs.room.messages.iter().chain(&inputs.room.tail) {
        if line.room != room || lines.iter().any(|seen| seen.sender == line.sender && seen.at_ms == line.at_ms && seen.text == line.text) {
            continue;
        }
        lines.push(line);
    }
    lines.sort_by_key(|line| line.at_ms);
    lines
}

/// How a sender reads in the group-state and pronoun lines: her own pronoun for her; otherwise as the Projector names a
/// person (`who_of`, K53): the bond's label, else the display name cut to a name, never a Matrix id.
fn label_of(line: &RoomLine, inputs: &Inputs) -> String {
    if line.sender == inputs.people.own_sender { forms(inputs.state).subj.to_owned() } else { who_of(&line.sender, &inputs.names()).to_string() }
}

/// The group state (`select.group_state`): the conversation as it stands over the room's last `group_lines` lines, in two
/// parts by who reads them (map 16.20.2, I16.12). `room` is who has been talking with whom ("X has been talking with Y", no word of it
/// readable as a quote: re-test R1 found "lately" narrated and once posted as something Kiko said), opening
/// with whoever turned to her here this turn: room state, the Projector's. `speaking` is the speech cues: a human waiting on her by name since she last spoke, a human's
/// question to the room that others have answered (one nobody answered is not mentioned), when a human last spoke, and how
/// many Mind lines in a row. They are for the stages that decide speech, the Persona and the Interpreter, and never the
/// Projector's, which must not steer. Never what she owes: the room's state, not her duty. Whom a line is to is read from
/// the names in it and Matrix's word. Each part is None when it says nothing.
struct Conversation {
    room: Option<String>,
    speaking: Option<String>,
}

fn conversation(inputs: &Inputs, tuning: &Tuning) -> Conversation {
    let lines = recent_lines(inputs);
    if lines.is_empty() || !tuning.select.group_state {
        return Conversation { room: None, speaking: None };
    }
    let own = inputs.people.own_sender;
    let names_her = |line: &RoomLine| line.sender != own && (line.to_her || [localpart(own), text(inputs.state, &["publicName"])].iter().any(|name| crate::address::names_whole_word(&line.text, name, false)));
    // Everything the parts say is over these lines: the room's last `group_lines`.
    let window = &lines[lines.len().saturating_sub(tuning.select.group_lines)..];
    let named_in = |line: &RoomLine| window.iter().filter(|other| other.sender != line.sender).find(|other| names_of(other, inputs).iter().any(|name| crate::address::names_whole_word(&line.text, name, false))).copied();
    // A human's last line, when it is a question to the room (no one named), and who has answered it since.
    let question = window.iter().rposition(|line| !is_mind(inputs, &line.sender)).filter(|at| {
        let line = window[*at];
        line.text.trim_end().ends_with('?') && !names_her(line) && named_in(line).is_none()
    });
    let mut answered: Vec<String> = Vec::new();
    // Whoever turned to her here this turn opens the line, newest first, whether or not their line is in the window
    // (map 16.21): no crowd and no clip cuts them from it.
    let mut talk: Vec<String> = Vec::new();
    for line in inputs.room.messages.iter().rev().filter(|line| line.to_her && line.sender != own && Some(line.room.as_str()) == turn_room(inputs)) {
        let pair = format!("{} has been talking with {}", label_of(line, inputs), forms(inputs.state).obj);
        if !talk.contains(&pair) {
            talk.push(pair);
        }
    }
    for (at, line) in window.iter().enumerate() {
        let speaker = label_of(line, inputs);
        let target = if names_her(line) { Some(forms(inputs.state).obj.to_owned()) } else { named_in(line).map(|other| label_of(other, inputs)) };
        let answers = question.is_some_and(|asked| at > asked && line.sender != window[asked].sender && target.as_ref().is_none_or(|target| *target == label_of(window[asked], inputs)));
        if answers {
            if !answered.contains(&speaker) {
                answered.push(speaker);
            }
            continue;
        }
        if question == Some(at) {
            continue;
        }
        let pair = match target {
            Some(target) => format!("{speaker} has been talking with {target}"),
            None => format!("{speaker} has been talking to the room"),
        };
        if !talk.contains(&pair) {
            talk.push(pair);
        }
    }
    let mut speaking = Vec::new();
    // A human waiting on her by name: a line of a human's that names or tags her, after her own last line. First, so
    // no clip cuts it; said only when true.
    let her_last = window.iter().rposition(|line| line.sender == own);
    if let Some(line) = window.iter().enumerate().rev().find(|(at, line)| her_last.is_none_or(|last| *at > last) && !is_mind(inputs, &line.sender) && names_her(line)).map(|(_, line)| line) {
        speaking.push(format!("{} is waiting on {}", label_of(line, inputs), forms(inputs.state).obj));
    }
    if let Some(asked) = question
        && !answered.is_empty()
    {
        speaking.push(format!("{} asked the room a question, and {} answered it", label_of(window[asked], inputs), answered.join("; ")));
    }
    if let Some(line) = window.iter().rev().find(|line| !is_mind(inputs, &line.sender)) {
        speaking.push(format!("{} last spoke {}", label_of(line, inputs), coarse_ms(inputs.now, line.at_ms)));
    }
    let minds_in_a_row = window.iter().rev().take_while(|line| is_mind(inputs, &line.sender)).count();
    if minds_in_a_row >= 2 {
        speaking.push(format!("the last {minds_in_a_row} lines are the Minds' alone"));
    }
    // Each part a sentence of its own: the lists inside a part use semicolons, and a label may hold a comma.
    let sentences = |parts: &[String]| parts.iter().map(|part| sentence(part)).collect::<Vec<_>>().join(" ");
    Conversation {
        room: (!talk.is_empty()).then(|| clip(&format!("- the conversation: {}", sentence(&talk.join("; "))), tuning.select.group_bytes)),
        speaking: (!speaking.is_empty()).then(|| clip(&sentences(&speaking), tuning.select.group_bytes)),
    }
}

/// The pronouns of everyone the packet names from the room: `tuning.pronouns` by Matrix id (the persona state has no
/// pronoun field for another person; `presentation.pronouns` is hers alone), and they/them for anyone it does not list.
/// Everyone the packet shows from the room, by a line of theirs, newest messages first, then the recent room lines: whom
/// the pronoun line names (`label_of`), and whom the Interpreter may mention (`name_of`).
fn people_in_view<'a>(inputs: &'a Inputs, tuning: &Tuning) -> Vec<&'a RoomLine> {
    let mut people: Vec<&RoomLine> = Vec::new();
    let messages = inputs.room.messages.iter();
    let shown_tail = recent_lines(inputs).into_iter().rev().take(tuning.select.group_lines.max(tuning.select.beat_tail_lines));
    for line in messages.chain(shown_tail) {
        if line.sender == inputs.people.own_sender || people.iter().any(|seen| seen.sender == line.sender) {
            continue;
        }
        people.push(line);
    }
    people
}

/// The pronouns of everyone `text` names by a handle (`Kiko`), from the tuning's table: anyone named, not only the
/// people in view (Soul's R6, E r6: "Kiko … I've told him"). Hers are not listed. `Kiko — she/her`, in the table's order.
pub(crate) fn named_pronouns(text: &str, tuning: &Tuning, own: &str) -> Vec<String> {
    let tokens: BTreeSet<String> = text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_lowercase).collect();
    tuning.pronouns.iter().filter(|(id, _)| id.as_str() != own && tokens.contains(&localpart(id).to_lowercase())).map(|(id, pronouns)| format!("{} \u{2014} {pronouns}", capitalized(localpart(id)))).collect()
}

fn pronoun_line(inputs: &Inputs, tuning: &Tuning) -> Option<String> {
    let parts: Vec<String> = people_in_view(inputs, tuning).iter().map(|line| format!("{} \u{2014} {}", label_of(line, inputs), tuning.pronouns.get(&line.sender).map_or(UNKNOWN_PRONOUNS, String::as_str))).collect();
    (!parts.is_empty()).then(|| clip(&format!("- pronouns: {}", parts.join("; ")), ALSO_HERE_BYTES))
}

/// How an item's content reaches the packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    /// As it is: shared, or private and this is the room where it may be said.
    Plain,
    /// "She knows privately: …": private, about someone who is not in the turn's room.
    Framed,
    /// Left out: private, and whom it concerns is in the room, or cannot be told apart from who is. Nothing private about
    /// a person is hinted at to their face.
    Omitted,
}

/// Whom a private item concerns.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Concerns {
    /// One person, keyed as her bonds key people.
    Person(String),
    /// The other member of the direct message a `room:!…` tag (or her line's room) names, when no person is named.
    Partner(String),
    /// No person named: private about everyone.
    Everyone,
}

/// Whether an item is private, and whom it concerns: the one owner of that reading, for the bonds and every pool. Private
/// is `extensions.privacy` "private", a `private` tag, or a tag naming a direct message (`room:!…`); anything else is
/// shared (None). It concerns the person its `target` (a bond's `object`) names when that is a person, else the person
/// an `about:` tag names, else the partner of the direct message its room tag names, else everyone. The convention is
/// the Persona State Standard's, read without a schema change.
fn concerns(people: &People, item: &Value) -> Option<Concerns> {
    let tags: Vec<&str> = items(item, &["tags"]).iter().filter_map(Value::as_str).collect();
    let direct = tags.iter().filter_map(|tag| tag.strip_prefix("room:")).find(|room| room.starts_with('!'));
    if text(item, &["extensions", "privacy"]) != "private" && !tags.contains(&"private") && direct.is_none() {
        return None;
    }
    let named = ["target", "object"].into_iter().find(|key| text(item, &[*key, "kind"]) == "person").map(|key| people.person_of(text(item, &[key, "id"])));
    let about = || tags.iter().find_map(|tag| tag.strip_prefix("about:")).map(|id| people.person_of(id));
    Some(match (named.filter(|id| !id.is_empty()).or_else(about).filter(|id| !id.is_empty()), direct) {
        (Some(person), _) => Concerns::Person(person),
        (None, Some(room)) => Concerns::Partner(room.to_owned()),
        (None, None) => Concerns::Everyone,
    })
}

/// Whether a room is a direct message: the mouth said so, or it is keyed by a room id, as only a direct message is.
fn direct(inputs: &Inputs, room: &str) -> bool {
    room.starts_with('!') || inputs.room.direct.iter().any(|direct| direct == room)
}

/// Who reads a direct message she posts in, by name, oldest speaker first: the others its lines show in it (`members`), each
/// as a line of theirs names them (`name_of`).
fn readers(inputs: &Inputs, room: &str) -> Vec<String> {
    let mut seen: Vec<&str> = Vec::new();
    let mut names = Vec::new();
    for line in inputs.room.tail.iter().chain(&inputs.room.messages).filter(|line| line.room == room && line.sender != inputs.people.own_sender) {
        if !seen.contains(&line.sender.as_str()) {
            seen.push(&line.sender);
            names.push(name_of(line, inputs));
        }
    }
    names
}

/// Everyone a room's lines show in it but her, keyed as her bonds key people. Matrix tells her body no membership, so a
/// member who never spoke in the lines she has is not counted.
fn members(inputs: &Inputs, room: &str) -> BTreeSet<String> {
    inputs.room.messages.iter().chain(&inputs.room.tail).filter(|line| line.room == room && line.sender != inputs.people.own_sender).map(|line| inputs.people.person_of(&line.sender)).collect()
}

/// How an item reaches the packet here, by whom it concerns (`concerns`; None is shared, and plain). Plain only where it
/// may be said: about one person, in a direct message with exactly her and that person; about a direct message's
/// partner, in that direct message, still only the two of them; about everyone, in a room of her own. Elsewhere it is
/// left out when whom it concerns is in the room (everyone always is, and a partner unnamed cannot be told apart), and
/// framed as known privately when they are not. Structural: whether a line fits its audience stays the Interpreter's
/// judgement.
fn scope(inputs: &Inputs, concerns: Option<&Concerns>, present: &BTreeSet<String>) -> Scope {
    let Some(concerns) = concerns else {
        return Scope::Plain;
    };
    let room = turn_room(inputs);
    let members = room.map(|room| members(inputs, room)).unwrap_or_default();
    // The one other person of a direct message that has exactly two members.
    let with = room.filter(|room| room_kind(inputs, room) == RoomKind::Direct && members.len() == 1).and_then(|_| members.first());
    match concerns {
        Concerns::Person(person) if with == Some(person) => Scope::Plain,
        Concerns::Person(person) if present.contains(person) || members.contains(person) => Scope::Omitted,
        Concerns::Person(_) => Scope::Framed,
        Concerns::Partner(dm) if with.is_some() && room == Some(dm.as_str()) => Scope::Plain,
        Concerns::Everyone if room.is_some_and(|room| room_kind(inputs, room) == RoomKind::Own) => Scope::Plain,
        Concerns::Partner(_) | Concerns::Everyone => Scope::Omitted,
    }
}

/// A part as a sentence: its first letter upper-cased, a full stop after it.
fn sentence(part: &str) -> String {
    let mut chars = part.chars();
    chars.next().map_or_else(String::new, |first| format!("{}{}.", first.to_uppercase(), chars.as_str()))
}



/// The pronouns of a person nobody listed.
const UNKNOWN_PRONOUNS: &str = "they/them";


// ---------------------------------------------------------------------------------------------
// Her body.

/// `word` with its first letter upper-cased.
pub(crate) fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| format!("{}{}", first.to_uppercase(), chars.as_str()))
}

/// What this turn can do, in words, from the affordances alone (map 16.6, 16.18): the body section's turn line. A derived sentence, never a constant.
pub(crate) fn turn_words(can: &[Affordance], her: Forms) -> String {
    let has = |affordance: Affordance| can.contains(&affordance);
    if has(Affordance::Perceive) { format!("this turn the room reaches {} as typed lines", her.obj) } else { format!("this turn no room reaches {}", her.obj) }
}

/// The body section's lines, the ids they name, and the ids of the entries the guard cut.
struct Body {
    lines: Vec<String>,
    ids: Vec<String>,
    clipped: Vec<String>,
}

/// Her body as the packet carries it: a line per live sense and actuator of `embodiment` (`- sense [id] label: summary
/// lacks`), then the turn line (`turn_words`). The turn line is always there; the entries share what `body_bytes` leaves
/// beside it and the heading, in the state's order, and an entry that does not fit is clipped to the room left, or left
/// out when no useful room is left; either way its id is reported as clipped. Nothing here reads guidance or the voice:
/// the body is state and code (I16.3).
fn body_lines(state: &Value, can: &[Affordance], her: Forms, body_bytes: usize) -> Body {
    let turn = format!("- {}.", turn_words(can, her));
    let heading = Section::Body.heading(her);
    let mut room = body_bytes.saturating_sub(heading.len() + 1 + turn.len() + 1);
    let mut body = Body { lines: Vec::new(), ids: Vec::new(), clipped: Vec::new() };
    let entries = items(state, &["embodiment", "senses"]).iter().map(|entry| ("sense", entry)).chain(items(state, &["embodiment", "actuators"]).iter().map(|entry| ("actuator", entry)));
    for (kind, entry) in entries.filter(|(_, entry)| live(entry)) {
        let id = text(entry, &["id"]).to_owned();
        let said = [text(entry, &["summary"]), text(entry, &["lacks"])].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
        let whole = one_line(&format!("- {kind} [{id}] {}: {said}", clip(text(entry, &["label"]), NAME_BYTES)));
        // Each line costs its newline too.
        let fits = whole.len() < room;
        let line = if fits { whole } else { clip(&whole, room.saturating_sub(1)) };
        if !fits {
            body.clipped.push(id.clone());
            if line.len() <= BODY_ENTRY_MIN {
                continue;
            }
        }
        room -= line.len() + 1;
        body.lines.push(line);
        body.ids.push(id);
    }
    body.lines.push(turn);
    body
}

// ---------------------------------------------------------------------------------------------
// The packet.

/// The sections of a packet's context, in the order they are rendered (map 16.5, I16.4). Each heading says what kind of
/// text its lines are; the Projector's frame says once what the headings mean. Her side of the conversation and her domain
/// are not among them: they are in her view, after the narration, whole (`Packet::in_view`, map 16.23.1).
#[derive(Clone, Copy)]
enum Section {
    /// What came of her last turn (`outcome`, map 16.16): first, so she meets it before anything else; its events only, no
    /// quote (map 16.29.10), while her view opens with the same rows told.
    Outcome,
    /// The hour, her mood, the room as it stands.
    Here,
    /// Her senses and actuators, and what this turn can do: how the moment reaches her and how she can answer.
    Body,
    /// The bonds of the people present.
    People,
    /// Her state's notes about her: anchored thoughts, values, what she said.
    Notes,
}

impl Section {
    fn heading(self, her: Forms) -> String {
        match self {
            Self::Outcome => format!("What came of {} last turn:", her.poss),
            Self::Here => "Here and now:".into(),
            Self::Body => format!("{} body:", capitalized(her.poss)),
            Self::People => format!("People here, as {} hold{} them:", her.subj, her.s),
            Self::Notes => format!("Notes about {}, set down at another time:", her.obj),
        }
    }
}

/// What a bond line takes beside its summary: its id, the label and the kind (each at most `NAME_BYTES`, rarely near it)
/// and the trust and friction words.
const BOND_HEAD_BYTES: usize = 80;
/// What the act of turning to her takes at the end of a bond line (map 16.21): ". Just now {name} turned to {obj}, here.",
/// the name at most `NAME_BYTES`. The people's guard holds it, so the act never pushes the bond it belongs beside off
/// the section.
const TURNED_BYTES: usize = NAME_BYTES + 40;

/// The guard of each section, in `Section` order (map 16.19.4, I16.8): the tuning's, and the people's derived (`people_guard`).
/// No section's guard is another's, so no section's content can displace another's.
fn guards(tuning: &Tuning, her: Forms) -> [usize; SECTIONS] {
    let select = &tuning.select;
    [select.outcome_bytes, select.here_bytes, select.body_bytes, people_guard(tuning, her), select.notes_bytes]
}

/// A moment as she reads it (Soul's R7 timestamp ledger): coarse and relative, never a clock time, so nothing she reads
/// gives her a time to recite. "just now", "a few minutes ago", "about half an hour ago", "about an hour ago", "earlier
/// this afternoon", "this morning", "last night", "yesterday evening", "Thursday afternoon", "13 November". Exact times
/// stay in the records and in the Interpreter's prompt.
pub(crate) fn coarse(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let part = part_of_day(at);
    match (now - at).num_minutes().max(0) {
        0..2 => "just now".to_owned(),
        2..15 => "a few minutes ago".to_owned(),
        15..45 => "about half an hour ago".to_owned(),
        45..90 => "about an hour ago".to_owned(),
        _ => match (now.date_naive() - at.date_naive()).num_days() {
            ..=0 if at.hour() < 5 && now.hour() >= 5 => "last night".to_owned(),
            ..=0 if part == part_of_day(now) => if part == "night" { "earlier tonight".to_owned() } else { format!("earlier this {part}") },
            ..=0 => format!("this {part}"),
            1 if at.hour() >= 21 => "late yesterday evening".to_owned(),
            1 if at.hour() < 5 => "early yesterday morning".to_owned(),
            1 => format!("yesterday {part}"),
            2..7 => format!("{} {part}", at.format("%A")),
            _ => at.format("%-d %B").to_string(),
        },
    }
}

/// `coarse` of a moment in Unix milliseconds.
fn coarse_ms(now: DateTime<Utc>, at_ms: u64) -> String {
    coarse(i64::try_from(at_ms).ok().and_then(DateTime::<Utc>::from_timestamp_millis).unwrap_or(now), now)
}

/// The part of the day a moment falls in, by UTC: morning, afternoon, evening or night.
fn part_of_day(at: DateTime<Utc>) -> &'static str {
    match at.hour() {
        5..12 => "morning",
        12..17 => "afternoon",
        17..21 => "evening",
        _ => "night",
    }
}

/// Her domain in her view (map 16.23.1, 16.23.3, 16.23.5): every item of the window, whole, newest first, under headings
/// that state the window: `New since {she} last looked ({time}):` for what came after her last wake, `Earlier, since
/// {time}:` for the floor's earlier items. Never a count, never a mention of what fell out: when the whole window does not
/// fit `domain_bytes`, the window shrinks from its old end a whole minute at a time, and the heading that holds the oldest
/// item kept states where it now starts (`New since {time}:` once it reaches the new items). When not even the newest
/// item fits, there is no view of her domain and the report says so. The Interpreter lists every item fetched, by id, so a
/// reach by name to one outside her view still resolves.
fn domain_view(inputs: &Inputs, her: Forms, room: usize) -> (Vec<DomainLine>, String, DomainShown) {
    let mut shown = DomainShown::default();
    let Some(digest) = inputs.domain.filter(|digest| !digest.items.is_empty()) else { return (Vec::new(), String::new(), shown) };
    let listed: Vec<DomainLine> = digest.items.iter().enumerate().map(|(at, item)| DomainLine { id: format!("d{}", at + 1), line: item.text.clone(), about: item.about.clone() }).collect();
    let heading = format!("{} domain, as {} look{} at it now:", capitalized(her.poss), her.subj, her.s);
    let looked = digest.last_look.filter(|at| *at > digest.since);
    let mut start = digest.since;
    loop {
        let kept: Vec<&Item> = digest.items.iter().filter(|item| item.at >= start).collect();
        let Some(oldest) = kept.last() else {
            shown.omitted = Some("not even the newest item fits the domain's guard");
            shown.left_out = digest.items.len();
            return (listed, String::new(), shown);
        };
        let lines = |items: &[&&Item]| items.iter().map(|item| item.text.clone()).collect::<Vec<_>>().join("\n");
        let mut parts = vec![heading.clone()];
        match looked {
            Some(look) if start <= look => {
                let (new, earlier): (Vec<&&Item>, Vec<&&Item>) = kept.iter().partition(|item| item.at > look);
                if !new.is_empty() {
                    parts.push(format!("New since {} last looked ({}):\n{}", her.subj, coarse(look, digest.now), lines(&new)));
                }
                if !earlier.is_empty() {
                    parts.push(format!("Earlier, since {}:\n{}", coarse(start, digest.now), lines(&earlier)));
                }
            }
            _ => parts.push(format!("New since {}:\n{}", coarse(start, digest.now), lines(&kept.iter().collect::<Vec<_>>()))),
        }
        let block = parts.join("\n");
        if block.len() <= room {
            shown.since = Some(start.to_rfc3339());
            shown.left_out = digest.items.len() - kept.len();
            return (listed, block, shown);
        }
        start = floor_minute(oldest.at) + chrono::Duration::minutes(1);
    }
}

/// What one bond line is allowed: a summary, its head, the act of turning to her, and its newline.
fn bond_allowance(tuning: &Tuning) -> usize {
    tuning.select.bond_summary_bytes.saturating_add(BOND_HEAD_BYTES).saturating_add(TURNED_BYTES).saturating_add(1)
}

/// The people's guard: its heading and the bonds a packet shows in full, each within `bond_allowance`.
pub(crate) fn people_guard(tuning: &Tuning, her: Forms) -> usize {
    Section::People.heading(her).len().saturating_add(tuning.select.people_full.saturating_mul(bond_allowance(tuning)))
}

const SECTIONS: usize = 5;

/// The bytes each section of the context took as rendered, its heading included, and the sections whose guard refused a
/// line: what `--select-only` reports. `domain` is the bytes of that part of her view (`in_view`), not of the context.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Sections {
    pub outcome: usize,
    pub here: usize,
    pub body: usize,
    pub people: usize,
    pub domain: usize,
    pub notes: usize,
    pub bound: Vec<&'static str>,
}

/// The context in headed sections, each under its own guard, which counts its heading with its lines. A heading with no
/// lines is left out.
struct Context {
    sections: [(String, Vec<String>); SECTIONS],
    guards: [usize; SECTIONS],
    /// Each section's rendered bytes plus one: its heading and each line count their newlines.
    used: [usize; SECTIONS],
    /// Whether a section's guard refused a line.
    bound: [bool; SECTIONS],
}

impl Context {
    fn new(guards: [usize; SECTIONS], her: Forms) -> Self {
        Self { sections: [Section::Outcome, Section::Here, Section::Body, Section::People, Section::Notes].map(|section| (section.heading(her), Vec::new())), guards, used: [0; SECTIONS], bound: [false; SECTIONS] }
    }

    fn cost(&self, section: Section, line: &str) -> usize {
        let (heading, lines) = &self.sections[section as usize];
        line.len() + 1 + if lines.is_empty() { heading.len() + 1 } else { 0 }
    }

    /// The bytes a section's guard has left.
    fn room(&self, section: Section) -> usize {
        (self.guards[section as usize] + 1).saturating_sub(self.used[section as usize])
    }

    /// How far a line is past its section's guard: 0 when it fits.
    fn over(&self, section: Section, line: &str) -> usize {
        self.cost(section, line).saturating_sub(self.room(section))
    }

    /// Adds a line whether or not it fits: only the hour and the mood, which the floor of `here_bytes` leaves room for,
    /// and the body's lines, which `body_lines` held to `body_bytes` itself.
    fn force(&mut self, section: Section, line: String) {
        self.used[section as usize] += self.cost(section, &line);
        self.sections[section as usize].1.push(line);
    }

    /// Adds a line if it fits its section's guard; a line that would pass it is refused whole, and the section is bound.
    fn push(&mut self, section: Section, line: String) -> bool {
        let fits = self.over(section, &line) == 0;
        if fits {
            self.force(section, line);
        } else {
            self.bound[section as usize] = true;
        }
        fits
    }

    fn render(&self) -> String {
        self.sections.iter().filter(|(_, lines)| !lines.is_empty()).map(|(heading, lines)| format!("{heading}\n{}", lines.join("\n"))).collect::<Vec<_>>().join("\n")
    }

    fn sizes(&self) -> Sections {
        let bytes = |section: Section| self.used[section as usize].saturating_sub(1);
        let names = ["outcome", "here", "body", "people", "notes"];
        Sections { outcome: bytes(Section::Outcome), here: bytes(Section::Here), body: bytes(Section::Body), people: bytes(Section::People), domain: 0, notes: bytes(Section::Notes), bound: names.into_iter().zip(self.bound).filter_map(|(name, bound)| bound.then_some(name)).collect() }
    }
}

/// What came of her last turn, as one form renders it (`line(at, quote_max)`), under its guard: `room` bytes for the lines,
/// each costing its newline. Quotes are clipped first: a line past the guard keeps its sentence and has its quote clipped,
/// leaving each later line room for its sentence and the least quote. Whatever still does not fit is counted in a last
/// line and listed in `unshown`, whole, never dropped silently (I16.11). A form with no quotes (the Projector's events)
/// has nothing to clip, and is only counted.
struct GuardedOutcome {
    lines: Vec<String>,
    unshown: Vec<String>,
    clipped: bool,
    bound: bool,
}

fn guarded_outcome(len: usize, line: &dyn Fn(usize, usize) -> String, room: usize, her: Forms) -> GuardedOutcome {
    let count = |more: usize| format!("- {more} more {} from {} last turn {} not shown here.", if more == 1 { "thing" } else { "things" }, her.poss, if more == 1 { "is" } else { "are" });
    let least: Vec<usize> = (0..len).map(|at| line(at, OUTCOME_QUOTE_MIN).len() + 1).collect();
    let counted = |shown: usize| if shown < len { count(len - shown).len() + 1 } else { 0 };
    // The most parts, in order, whose least lines fit beside the count of the rest.
    let shown = (0..=len).rev().find(|&shown| least[..shown].iter().sum::<usize>() + counted(shown) <= room).unwrap_or(0);
    let mut out = GuardedOutcome { lines: Vec::new(), unshown: Vec::new(), clipped: false, bound: shown < len };
    let mut used = 0;
    for at in 0..shown {
        let reserve: usize = least[at + 1..shown].iter().sum::<usize>() + counted(shown);
        let past = |text: &str| (used + text.len() + 1 + reserve).saturating_sub(room);
        let mut text = line(at, usize::MAX);
        let mut quote_max = text.len();
        while past(&text) > 0 && quote_max > OUTCOME_QUOTE_MIN {
            quote_max = quote_max.saturating_sub(past(&text)).max(OUTCOME_QUOTE_MIN);
            text = line(at, quote_max);
            (out.clipped, out.bound) = (true, true);
        }
        used += text.len() + 1;
        out.lines.push(text);
    }
    if shown < len {
        out.lines.push(count(len - shown));
        out.unshown = (shown..len).map(|at| line(at, usize::MAX)).collect();
    }
    out
}

/// Her standing tendencies (`affect.socialBiases` over `TENDENCY_MIN`, the strongest first) in words, for her identity: each
/// by its name, how strong it is, its summary and its behavioural pull, under a stance's privacy (`scope`), the lot within
/// `TENDENCIES_BYTES`, a line that would pass it clipped to the room left (`TENDENCY_LEAST`), its id reported as clipped.
/// With the words of those shown as known privately.
fn tendencies(inputs: &Inputs, present: &BTreeSet<String>) -> (String, Vec<String>, Vec<String>) {
    let her = forms(inputs.state);
    let heading = format!("{} standing tendencies:", capitalized(her.poss));
    let mut biases: Vec<(f64, &Value)> = items(inputs.state, &["affect", "socialBiases"]).iter().filter(|bias| live(bias)).filter_map(|bias| number(bias, &["value"]).filter(|value| *value > TENDENCY_MIN).map(|value| (value, bias))).collect();
    biases.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (mut lines, mut private, mut clipped, mut used) = (Vec::new(), Vec::new(), Vec::new(), heading.len());
    for (value, bias) in biases {
        let scope = scope(inputs, concerns(&inputs.people, bias).as_ref(), present);
        let said = [text(bias, &["summary"]), text(bias, &["behavioralPull"])].into_iter().filter(|part| !part.is_empty()).map(|part| capitalized(&ended(&one_line(part)))).collect::<Vec<_>>().join(" ");
        let said = match scope {
            Scope::Omitted => continue,
            Scope::Framed if !said.is_empty() => format!("{} knows privately: {said}", her.cap_subj),
            _ => said,
        };
        let name = clip(&one_line(text(bias, &["name"])), NAME_BYTES);
        let line = if said.is_empty() { format!("- {name}, {}", strength_words(value)) } else { format!("- {name}, {}: {said}", strength_words(value)) };
        let room = TENDENCIES_BYTES.saturating_sub(used + 1);
        let line = if line.len() <= room {
            line
        } else {
            clipped.push(text(bias, &["id"]).to_owned());
            if room < TENDENCY_LEAST {
                continue;
            }
            clip(&line, room)
        };
        used += 1 + line.len();
        if scope == Scope::Framed {
            private.push(one_line(&said));
        }
        lines.push(line);
    }
    (if lines.is_empty() { String::new() } else { format!("{heading}
{}", lines.join("
")) }, private, clipped)
}

pub(crate) fn select(inputs: &Inputs, tuning: &Tuning) -> Packet {
    let mut draw = Draw(inputs.seed);
    let (name, voice, identity_clipped) = identity_of(inputs.state, tuning);
    let mut clipped: Vec<String> = if identity_clipped { vec!["(identity)".to_owned()] } else { Vec::new() };
    // Who is present and who turned to her: the arrival on their own lines, and the bridges to their words, from one
    // reading, so the two never disagree (map 16.21).
    let present = present_people(inputs, tuning);
    let turned = turned_to_her(inputs);
    let (elsewhere, elsewhere_lines) = elsewhere_heard(inputs, tuning);
    let elsewhere_shown: Vec<String> = elsewhere_lines.iter().map(|line| line.event.clone()).collect();
    let (stimulus, heard, bridged, overflow, earlier_shown) = match inputs.kind {
        TurnKind::Chat => chat_stimulus(inputs, tuning, &present, &turned),
        TurnKind::Beat => {
            let (stimulus, heard) = beat_pages(inputs, tuning);
            (stimulus, heard, String::new(), Overflow::default(), Vec::new())
        }
        TurnKind::FollowUp => (clip(&format!("{} just found: {}", forms(inputs.state).cap_subj, inputs.observation.unwrap_or("nothing")), tuning.select.stimulus_bytes), String::new(), String::new(), Overflow::default(), Vec::new()),
        TurnKind::Reflection => (reflection_stimulus(inputs, tuning), String::new(), String::new(), Overflow::default(), Vec::new()),
    };
    // What reaches her on a turn no one spoke to her, as the Projector is shown it: never the words said to her (I16.7).
    // A follow-up's finding and a reflection's stock-take are no one's speech, and stay. A chat turn's is room state.
    let arrival = match inputs.kind {
        TurnKind::Chat => String::new(),
        TurnKind::Beat => beat_contacts(inputs, tuning),
        TurnKind::FollowUp | TurnKind::Reflection => stimulus.clone(),
    };

    // Each section under its own guard: here and now, the hour and the mood always, then the pronouns, the conversation
    // and the names of the people present without a bond line; the body; a bond line per person present while they fit;
    // the notes.
    let her = forms(inputs.state);
    let mut context = Context::new(guards(tuning, her), her);
    // Her own posted lines are never what she was sent: the echo check compares against others' words only.
    let others = |line: &RoomLine| line.sender != inputs.people.own_sender;
    let bodies: Vec<String> = match inputs.kind {
        TurnKind::Chat => inputs.room.messages.iter().chain(earlier_shown.iter().copied()).filter(|line| others(line)).flat_map(|line| shown_words(line, inputs.people.own_sender)).collect(),
        TurnKind::Beat => beat_tail(inputs, tuning).iter().filter(|line| others(line)).flat_map(|line| shown_words(line, inputs.people.own_sender)).collect(),
        TurnKind::FollowUp | TurnKind::Reflection => Vec::new(),
    };
    // What she may reply to (map 16.20.8 (D), K20): the lines of others in the turn's room whose words this packet shows
    // her, oldest first, as K19's earlier lines then the new ones; a beat's tail lines. Each by a short id; the mouth's event
    // is the actuator's handle, never shown to a model.
    let replyable: Vec<&RoomLine> = match inputs.kind {
        TurnKind::Chat => earlier_shown.iter().copied().chain(&inputs.room.messages).collect(),
        TurnKind::Beat => beat_tail(inputs, tuning),
        TurnKind::FollowUp | TurnKind::Reflection => Vec::new(),
    };
    let quotable: Vec<Quotable> = replyable
        .into_iter()
        .filter(|line| line.sender != inputs.people.own_sender && !line.event.is_empty() && Some(line.room.as_str()) == turn_room(inputs))
        .enumerate()
        .map(|(at, line)| Quotable { id: format!("q{}", at + 1), event: line.event.clone(), room: line.room.clone(), who: name_of(line, inputs), sender: line.sender.clone(), at_ms: line.at_ms, text: line.text.clone() })
        .collect();
    // What came of her last turn, first and under its own guard in each place, so nothing else can crowd it out (map
    // 16.20.5, I16.11), in the one table's two forms (map 16.29.10): the Projector's packet opens with the events, no quote
    // in any of them (I16.7); her view opens with the same rows told, her words verbatim.
    let mut unshown: Vec<String> = Vec::new();
    let mut outcome_view = String::new();
    if let Some(outcome) = &inputs.history.last {
        let heading = Section::Outcome.heading(her);
        let room = tuning.select.outcome_bytes.saturating_sub(heading.len());
        // Her domain's repos and campaigns: the only ones the Projector is told a read by name (K46).
        let domain: Vec<String> = inputs.domain.into_iter().flat_map(|digest| &digest.items).map(|item| match &item.about {
            About::Repo(name) | About::Campaign(name) => name.clone(),
        }).collect();
        let events = guarded_outcome(outcome.len(), &|at, _| outcome.event(at, her, &domain), room, her);
        for line in events.lines {
            context.force(Section::Outcome, line);
        }
        let told = guarded_outcome(outcome.len(), &|at, quote_max| outcome.told(at, her, quote_max), room, her);
        if !told.lines.is_empty() {
            outcome_view = format!("{heading}\n{}", told.lines.join("\n"));
        }
        if told.clipped {
            clipped.push("(outcome)".to_owned());
        }
        context.bound[Section::Outcome as usize] = events.bound || told.bound;
        unshown = told.unshown;
    }
    let present_ids: BTreeSet<String> = present.iter().map(|(id, _)| id.clone()).collect();
    let bonds = items(inputs.state, &["affect", "socialBonds"]);
    context.force(Section::Here, format!("- now: {}, {}", inputs.now.format("%A %-d %B"), part_of_day(inputs.now)));
    if let Some(mood) = mood_line(inputs) {
        context.force(Section::Here, mood);
    }
    let mut ids = Vec::new();
    // Her body is fixed like the hour, within its own guard: the moment is perceived through it.
    let body = body_lines(inputs.state, inputs.affordances, her, tuning.select.body_bytes);
    for line in body.lines {
        context.force(Section::Body, line);
    }
    ids.extend(body.ids);
    clipped.extend(body.clipped);
    let mut named = Vec::new();
    let mut private = Vec::new();
    let mut full = 0;
    // Whoever turned to her this turn is placed first, so a bond line's room goes to them before anyone else present.
    let arrived = |id: &String| turned.iter().any(|(person, _)| person == id);
    let order = present.iter().filter(|(id, _)| arrived(id)).chain(present.iter().filter(|(id, _)| !arrived(id)));
    // The people present first, then the bonds of people the lines she is shown name though they are not here (map 16.38.8),
    // all under `people_full`.
    let mut shown: Vec<Placed> = order
        .map(|(id, name)| Placed { id: id.clone(), name: name.clone(), turned: turned.iter().find(|(person, _)| person == id).map(|(_, place)| place.as_str()), absent: false, bond: bonds.iter().find(|bond| live(bond) && inputs.people.person_of(text(bond, &["object", "id"])) == *id) })
        .collect();
    shown.extend(named_absent(inputs, &present_ids).into_iter().map(|(bond, name)| Placed { id: inputs.people.person_of(text(bond, &["object", "id"])), name, turned: None, absent: true, bond: Some(bond) }));
    let allowance = bond_allowance(tuning);
    for Placed { id, name, turned, absent, bond } in shown {
        // Unbonded, or no room for the bond line: named on the also-here line, with the act when there was one.
        let also = match turned {
            Some("here") => format!("{name}, who turned to {} just now", her.obj),
            Some(place) => format!("{name}, who turned to {} just now, {place}", her.obj),
            None => name.to_string(),
        };
        match bond {
            Some(bond) if full < tuning.select.people_full => {
                let scope = scope(inputs, concerns(&inputs.people, bond).as_ref(), &present_ids);
                let read = read_clause(inputs, &id, &present_ids);
                let head = if absent { format!("{name} (named, not here)") } else { name.to_string() };
                // Her read and what moved the bond ride along only where the line still fits what one bond is allowed.
                let notes = bond_notes(bond, scope, read.as_ref().map(|(clause, _)| clause.as_str()));
                let with = bond_line(bond, &head, tuning, scope, her, turned, &notes);
                let (line, kept) = if with.len() < allowance { (with, true) } else { (bond_line(bond, &head, tuning, scope, her, turned, &[]), false) };
                if context.push(Section::People, line) {
                    full += 1;
                    ids.push(text(bond, &["id"]).to_owned());
                    if scope != Scope::Omitted && one_line(text(bond, &["summary"])).len() > tuning.select.bond_summary_bytes {
                        clipped.push(text(bond, &["id"]).to_owned());
                    }
                    if scope == Scope::Framed {
                        private.extend([text(bond, &["summary"]), text(bond, &["lastEvidence", "claim"])].into_iter().filter(|words| !words.is_empty()).map(one_line));
                    }
                    if kept {
                        private.extend(read.and_then(|(_, private)| private));
                    }
                } else if !absent {
                    named.push((also, turned.is_some()));
                }
            }
            _ if !absent => named.push((also, turned.is_some())),
            _ => {}
        }
    }
    let (domain, domain_view, domain_shown) = domain_view(inputs, her, tuning.select.domain_bytes);
    // Here's room lines take its room by priority (map 16.21): the conversation, which opens with whoever turned to her
    // here; the arrivals on the also-here line (its least line, reserved); the pronouns, clipped to what is left; the
    // other names present. They are rendered in reading order: the pronouns, the conversation, the also-here line.
    let conversation = conversation(inputs, tuning);
    let reserve = if named.iter().any(|(_, turned)| *turned) { also_here(&named, 0).map_or(0, |least| least.len() + 1) } else { 0 };
    let mut left = context.room(Section::Here);
    let mut bound = false;
    // A line that fits the room left, less `keep`, whole; else clipped to it when that leaves `least` bytes; else none.
    let mut fitted = |line: Option<String>, keep: usize, least: usize| -> Option<String> {
        let line = line?;
        let room = left.saturating_sub(keep + 1);
        let fit = if line.len() <= room {
            line
        } else {
            bound = true;
            if room < least {
                return None;
            }
            clip(&line, room)
        };
        left -= fit.len() + 1;
        Some(fit)
    };
    let talk = fitted(conversation.room, reserve, usize::MAX);
    let pronouns = fitted(pronoun_line(inputs, tuning), reserve, PRONOUNS_LEAST);
    let also = also_here(&named, left.saturating_sub(1));
    for line in [pronouns, talk, also].into_iter().flatten() {
        context.push(Section::Here, line);
    }
    context.bound[Section::Here as usize] |= bound;

    // What the room is touching: the content words of what was said there, and of a follow-up's finding.
    let touching: BTreeSet<String> = inputs.room.messages.iter().chain(&inputs.room.tail).map(|line| line.text.as_str()).chain(inputs.observation).flat_map(content_words).collect();
    let (slotted, pool): (Vec<Candidate>, Vec<Candidate>) = candidates(inputs, tuning, &present_ids, &touching).into_iter().partition(|candidate| matches!(candidate.pool, Pool::ShortTerm | Pool::Pressure | Pool::Intention));
    let (mut noted, slotted): (Vec<Candidate>, Vec<Candidate>) = slotted.into_iter().partition(|candidate| candidate.pool == Pool::ShortTerm);
    let (mut pressing, mut meaning): (Vec<Candidate>, Vec<Candidate>) = slotted.into_iter().partition(|candidate| candidate.pool == Pool::Pressure);
    // Her unresolved short-term notes, every one, before the draw and outside it (T6: drawn, a note about the person
    // waking her was listed on 17 of 38 such wakes in R18), each whole as every item is, under the notes' guard. Past
    // the guard the rest are left out of this wake and the notes section is bound: the notes least about who is here,
    // least important and least touched by the room go first, and nothing is drawn after them.
    noted.sort_by(|a, b| b.log_score.total_cmp(&a.log_score));
    let mut taken: Vec<Candidate> = Vec::new();
    let mut fits = true;
    for candidate in noted {
        fits = fits && context.push(Section::Notes, candidate.line.clone());
        if fits {
            taken.push(candidate);
        }
    }
    // Then her strongest drives and her most urgent ready intentions: fixed lines under the same guard, never drawn, so what
    // presses on her and what she means to do are with her each wake.
    for (slot, cap) in [(&mut pressing, PRESSURES_SHOWN), (&mut meaning, INTENTIONS_SHOWN)] {
        slot.sort_by(|a, b| b.log_score.total_cmp(&a.log_score));
        for candidate in slot.drain(..).take(cap) {
            fits = fits && context.push(Section::Notes, candidate.line.clone());
            if fits {
                taken.push(candidate);
            }
        }
    }
    // Gumbel-top-k over log(score)/T orders the candidates as sampling without replacement from the softmax would; each
    // is then included with a probability its score sets, so a cap is a maximum, never a target.
    let temperature = tuning.select.temperature;
    let mut keyed: Vec<(f64, bool, Candidate)> = pool
        .into_iter()
        .map(|candidate| {
            let key = candidate.log_score / temperature + draw.gumbel();
            let include = draw.unit() < 1.0 - (-candidate.log_score.exp() / tuning.select.inclusion_score).exp();
            (key, include, candidate)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));

    for (_, include, candidate) in keyed.into_iter().filter(|_| fits) {
        if !include || taken.iter().filter(|kept| kept.pool == candidate.pool).count() >= cap_of(candidate.pool, tuning) {
            continue;
        }
        // Length-neutral (I16.5): the fill stops at the first candidate that would pass the budget, so a shorter item with
        // a lower score never takes a longer one's place.
        if !context.push(Section::Notes, candidate.line.clone()) {
            break;
        }
        taken.push(candidate);
    }
    taken.sort_by_key(|candidate| candidate.pool);
    // The same lines, the same bytes, rendered by pool rather than in the order the draw took them.
    context.sections[Section::Notes as usize].1 = taken.iter().map(|candidate| candidate.line.clone()).collect();
    // The lens is drawn from what the packet holds: never a want, a memory or a wondering it does not carry.
    let present_names: Vec<Who> = present.iter().map(|(_, name)| name.clone()).collect();
    let lens = draw_lens(&tuning.lens, &present_names, &taken, &mut draw);
    let present_names: Vec<String> = present_names.iter().map(Who::to_string).collect();
    ids.extend(taken.iter().map(|candidate| candidate.id.clone()));
    private.extend(taken.iter().filter_map(|candidate| candidate.private.clone()));
    clipped.extend(taken.iter().filter(|candidate| candidate.clipped).map(|candidate| candidate.id.clone()));
    // What she may add to: her last turn's lines, in the turn's room only.
    let here = turn_room(inputs);
    let amendable = inputs.history.last.iter()
        .flat_map(|last| &last.posted)
        .filter(|posted| Some(posted.room.as_str()) == here)
        .enumerate()
        .map(|(at, posted)| Amendable { id: format!("a{}", at + 1), event: posted.event.clone(), room: posted.room.clone(), text: posted.text.clone() })
        .collect();
    // Her short-term notes shown, by id, for the Interpreter (map 16.35.4): the only memories a turn can settle, so a
    // crystallized memory is never offered as one (T6).
    let memories = taken.iter().filter(|candidate| candidate.pool == Pool::ShortTerm).enumerate().map(|(at, candidate)| Remembered { id: format!("m{}", at + 1), entry: candidate.id.clone(), words: candidate.words.clone() }).collect();
    let selected = taken.into_iter().map(|candidate| Pick { id: candidate.id, pool: candidate.pool, log_score: candidate.log_score }).collect();
    // Her view (map 16.23.1, 16.29.10): what came of her last turn, then her side of the conversation (map 16.24.1), then
    // her domain; the room follows them in what she reads (`narrate::read_after`).
    let exchange_view = inputs.exchange.map(|exchange| exchange::render(exchange, her, tuning.select.exchange_bytes, inputs.now)).unwrap_or_default();
    let already_read = inputs.exchange.map(|exchange| exchange.tried.clone()).unwrap_or_default();
    let refused_reads = inputs.exchange.map(|exchange| exchange.refused.clone()).unwrap_or_default();
    let in_view = [outcome_view.as_str(), exchange_view.as_str(), domain_view.as_str()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
    let mut sections = context.sizes();
    sections.domain = domain_view.len();
    let now_ms = u64::try_from(inputs.now.timestamp_millis()).unwrap_or_default();
    let readers = here.filter(|room| room_kind(inputs, room) == RoomKind::Direct).map(|room| readers(inputs, room)).unwrap_or_default();
    let (tendencies, tendencies_private, tendencies_clipped) = tendencies(inputs, &present_ids);
    private.extend(tendencies_private);
    clipped.extend(tendencies_clipped);
    Packet { kind: inputs.kind, seed: inputs.seed, lens, name, voice, tendencies, context: context.render(), sections, stimulus, heard, bridged, elsewhere, elsewhere_shown, overflow, present: present_names, ids, selected, forms: her, people: people_in_view(inputs, tuning).iter().map(|line| (name_of(line, inputs), line.sender.clone())).collect(), affordances: inputs.affordances.to_vec(), room: turn_room(inputs).map(str::to_owned), room_kind: turn_room(inputs).map_or(RoomKind::Public, |room| room_kind(inputs, room)), readers, bodies, private, clipped, amendable, quotable, domain, domain_shown, in_view, now_ms, own_sender: inputs.people.own_sender.to_owned(), already_read, refused_reads, arrival, speaking: conversation.speaking.unwrap_or_default(), unshown, memories }
}
