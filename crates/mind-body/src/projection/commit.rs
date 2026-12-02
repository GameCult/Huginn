//! The commit's applier (map 16.38.7, 16.38.9): the one path by which a wake changes her state. The Interpreter never writes
//! state; it answers `Deltas`, directions in six families, and `apply` decides how far each goes, by the bounds below, and
//! refuses what it may not do, with a typed reason (`Why`) the receipt keeps. Self and Life put from outside
//! (`persona-only-state-writers-self-and-life`); her own write is this module's.
//!
//! What a wake may touch, and nothing else (the list of 16.38.9):
//! - `thoughtMemory.*`: notes remembered, wonderings, notes settled into `resolved` or `crystallized`;
//! - `affect.socialBonds` (trust, tension and intensity move `BOND_STEP` a wake; a summary only with a why, the old one going to
//!   `lastEvidence`), `affect.statusReads` (upserted by person and kind, cooling and retiring with age) and
//!   `affect.moodDimensions` (a feeling set by its strength, decaying with a half-life of `FEELING_HALF_LIFE_HOURS`);
//! - the existing items of `affect.needs` and `agencyPressure.pressures` (intensity moves `DRIVE_STEP`; never created here);
//! - `affect.doctrineStances`, and `values`, `publicName`, `publicDescription` and `presentation`, which are identity: each
//!   change is returned as an `IdentityDiff` for the drain to post, and is refused when nothing would show it
//!   (`identity-write-all-visible`);
//! - `activationProfile.situationalState.*.currentActivation`, by each trait's own plasticity;
//! - the intentions of `candidateActions` (`customActionType` `intention`): at most `INTENTIONS_MAX` added a wake, each
//!   expiring within a week. Nothing enforces or tracks one as a promise (`candidate-actions-lived`).
//!
//! Every text it keeps is refused when it is empty, over `MEMORY_BYTES`, or carries someone else's words (`quotes`, I16.7:
//! no one's line reaches the Projector by way of her state). A refusal is per item and never retried. A resolved short-term
//! note older than `RESOLVED_KEPT_DAYS` is removed.
//!
//! The drain and the simulator apply through this one function. The caller validates the whole document before it puts it.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::narrate::heard_overlap;
use super::select::People;
use super::span;

/// How long a resolved short-term memory, or a retired intention, is kept before the commit removes it.
const RESOLVED_KEPT_DAYS: i64 = 7;
/// The longest kept text, in bytes, once trimmed.
const MEMORY_BYTES: usize = 600;
/// The most notes (remembered or wondered) a wake keeps.
const NOTES_MAX: usize = 4;
/// The most notes a wake settles, into `resolved` or `crystallized` together.
const SETTLES_MAX: usize = 2;
/// How far a bond's trust, tension or intensity moves in a wake.
const BOND_STEP: f64 = 0.08;
/// A bond with someone she has none with yet starts here: trust, tension, intensity.
const NEW_BOND: (f64, f64, f64) = (0.5, 0.1, 0.2);
/// How far a need's or a pressure's intensity moves in a wake.
const DRIVE_STEP: f64 = 0.12;
/// A need or pressure cooling this long is resolved.
const DRIVE_RESOLVES_DAYS: i64 = 7;
/// `currentActivation` moves at most plasticity times this a wake, and drifts to its mean by plasticity times `MOOD_DRIFT`.
const MOOD_MOVE: f64 = 0.25;
const MOOD_DRIFT: f64 = 0.1;
/// A named feeling halves in this long; one set this wake rises at most `FEELING_RISE` over its decayed value; one under
/// `FEELING_FLOOR` is removed.
const FEELING_HALF_LIFE_HOURS: f64 = 8.0;
const FEELING_RISE: f64 = 0.35;
const FEELING_FLOOR: f64 = 0.05;
/// A feeling's name is a short label: longer is refused.
const FEELING_NAME_BYTES: usize = 24;
/// A status read cools after this many days without renewal, and retires after the second.
const READ_COOLS_DAYS: i64 = 3;
const READ_RETIRES_DAYS: i64 = 10;
/// The most intentions a wake adds, and the longest any lives, in hours.
const INTENTIONS_MAX: usize = 3;
const INTENTION_HOURS_MAX: i64 = 168;
/// A line of at least this many words whose word trigrams are at least `ECHO_OVERLAP` of what she heard is an echo; and the
/// run of this many consecutive words shared with a line she was shown is a quote.
const ECHO_MIN_WORDS: usize = 8;
const ECHO_OVERLAP: f64 = 0.8;

/// The six families of what the Interpreter proposes (map 16.38.7). Every field is optional, and `{}` is "nothing moved". A
/// direction is a word, never a number: code decides how far.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Deltas {
    pub notes: Notes,
    pub people: Personal,
    pub feeling: Feeling,
    pub drives: Drives,
    #[serde(rename = "self")]
    pub identity: Selfhood,
    pub intend: Intend,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Notes {
    pub remember: Vec<Remember>,
    pub settle: Vec<Settle>,
    pub wonder: Vec<Wonder>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Remember {
    pub text: String,
    pub about: Vec<String>,
    pub importance: Option<f64>,
    pub private: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Settle {
    pub id: String,
    /// `resolved` or `memory`.
    pub into: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Wonder {
    pub text: String,
    pub about: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Personal {
    pub bonds: Vec<BondDelta>,
    pub reads: Vec<ReadDelta>,
}

/// One bond's directions: `up` or `down` for trust, tension and closeness (the bond's intensity).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct BondDelta {
    pub person: String,
    pub trust: Option<String>,
    pub tension: Option<String>,
    pub closeness: Option<String>,
    pub kind: Option<String>,
    pub summary: Option<String>,
    pub why: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct ReadDelta {
    pub person: String,
    pub kind: String,
    pub summary: String,
    pub confidence: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Feeling {
    pub feelings: Vec<FeelingDelta>,
    pub mood: Mood,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct FeelingDelta {
    pub name: String,
    pub strength: f64,
    pub about: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Mood {
    pub valence: Option<String>,
    pub arousal: Option<String>,
    pub dominance: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Drives {
    pub needs: Vec<DriveDelta>,
    pub pressures: Vec<DriveDelta>,
}

/// `toward` is `up`, `down`, or `met` (a need) or `eased` (a pressure).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct DriveDelta {
    pub id: String,
    pub toward: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Selfhood {
    pub stances: Vec<StanceDelta>,
    pub identity: IdentityDelta,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct StanceDelta {
    pub id: Option<String>,
    pub principle: String,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct IdentityDelta {
    #[serde(rename = "publicName")]
    pub public_name: Option<String>,
    #[serde(rename = "publicDescription")]
    pub public_description: Option<String>,
    pub presentation: PresentationDelta,
    pub values: Vec<ValueDelta>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct PresentationDelta {
    #[serde(rename = "voiceSummary")]
    pub voice_summary: Option<String>,
    pub pronouns: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct ValueDelta {
    pub id: Option<String>,
    pub label: String,
    pub summary: String,
    pub priority: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Intend {
    pub add: Vec<Intention>,
    pub ready: Vec<String>,
    pub drop: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Intention {
    pub summary: String,
    pub target: Option<String>,
    pub urgency: Option<f64>,
    pub expires_in_hours: i64,
    /// `later` or `ready`.
    pub readiness: Option<String>,
}

/// What the wake heard, which no kept text may carry (I16.7), and whom it can name.
#[derive(Clone, Debug, Default)]
pub(crate) struct Heard {
    /// The wake's room, when it had one: a note made there carries its tag.
    pub room: Option<String>,
    /// The bodies of the lines others wrote that she was shown, her tail and what she read.
    pub lines: Vec<String>,
    /// The people present or named this wake, by the key their bonds use (`People::person_of`): the only ones a bond or a read
    /// may be made for, so a name the model invents makes no one.
    pub people: Vec<String>,
    /// How a person is keyed in her state.
    pub operators: Vec<String>,
    pub minds: Vec<String>,
    /// Whether an identity change would be posted where people see it (`identity-write-all-visible`): none is made when not.
    pub identity_visible: bool,
    /// One line for each tool call her agent made this wake (`interpret::acts_of`), in order; none when no agent ran (the simulator).
    pub acts: Option<Vec<String>>,
}

impl Heard {
    /// The key a person goes by in her state.
    pub(crate) fn key_of(&self, id: &str) -> String {
        People { operators: &self.operators, minds: &self.minds, own_sender: "" }.person_of(id)
    }
}

/// Why the commit applied nothing of one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Why {
    /// A text it keeps is empty.
    Empty,
    /// Over `MEMORY_BYTES`.
    Long,
    /// Mostly the words of a line she was shown, or a run of `ECHO_MIN_WORDS` of them in a row (I16.7).
    Echo,
    /// A wake keeps `NOTES_MAX` notes, settles `SETTLES_MAX`, adds `INTENTIONS_MAX` intentions and makes one stance or value change.
    OverBound,
    /// The id names nothing in her state; a wake creates no need and no pressure.
    UnknownId,
    /// The person is neither present nor named this wake and has no bond.
    UnknownPerson,
    /// A direction, kind or target the contract does not name.
    NotNamed,
    /// A summary changes only with a why.
    Unexplained,
    /// An intention expires within a week and not before it is made.
    BadExpiry,
    /// No room shows an identity change, so none is made.
    NoReviewRoom,
    /// An intention already open says the same words, up to case and spacing.
    Duplicate,
}

/// One change of her identity, for the drain to post: the field, and its value before and after.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct IdentityDiff {
    pub field: String,
    pub before: Value,
    pub after: Value,
}

/// What the commit did with one wake's deltas: what changed, what it refused and why, how many old items it removed, and
/// the identity changes to post.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct Applied {
    pub changes: Vec<Value>,
    pub refused: Vec<Value>,
    pub pruned: usize,
    pub identity: Vec<IdentityDiff>,
}

/// Whether a note carries someone's words (I16.7): an echo of what she was shown, or a run of `ECHO_MIN_WORDS` consecutive
/// words shared with any one of its lines, which a lead-in and words of her own around it hide from the trigram share. What it
/// gives up: a note that names a long title verbatim is refused whole.
fn quotes(note: &str, bodies: &[String]) -> bool {
    let long = |text: &str| span::tokens(text).count() >= ECHO_MIN_WORDS;
    let echo = long(note) && (heard_overlap(note, &bodies.join("\n")) >= ECHO_OVERLAP || bodies.iter().any(|body| long(body) && heard_overlap(body, note) >= ECHO_OVERLAP));
    let words: Vec<String> = span::tokens(note).collect();
    let runs: BTreeSet<&[String]> = words.windows(ECHO_MIN_WORDS).collect();
    echo || (!runs.is_empty() && bodies.iter().any(|body| span::tokens(body).collect::<Vec<_>>().windows(ECHO_MIN_WORDS).any(|run| runs.contains(run))))
}

/// A named feeling's value after `hours` since it was set: it halves every `FEELING_HALF_LIFE_HOURS`. The one decay.
pub(super) fn decayed(value: f64, hours: f64) -> f64 {
    value * 0.5_f64.powf(hours.max(0.0) / FEELING_HALF_LIFE_HOURS)
}

fn when(value: &Value) -> Option<DateTime<Utc>> {
    value["updatedAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc))
}

fn step(value: f64, direction: f64, bound: f64) -> f64 {
    (value + direction * bound).clamp(0.0, 1.0)
}

/// `+1` for `up`, `-1` for `down`, else none.
fn heading(word: &str) -> Option<f64> {
    match word.trim() {
        "up" => Some(1.0),
        "down" => Some(-1.0),
        _ => None,
    }
}

/// The value at `path` when every step of it is there: a write never makes a part of her state that was not.
fn at_mut<'v>(state: &'v mut Value, path: &[&str]) -> Option<&'v mut Value> {
    path.iter().try_fold(state, |at, part| at.get_mut(*part))
}

fn is_intention(action: &Value) -> bool {
    action["actionType"] == "custom" && action["customActionType"] == "intention"
}

fn slug(text: &str) -> String {
    text.to_lowercase().split_whitespace().collect::<Vec<_>>().join("-")
}

const BOND_KINDS: [&str; 9] = ["ally", "friend", "collaborator", "mentor", "ward", "rival", "audience", "community_member", "unknown"];
const READ_KINDS: [&str; 9] = ["attention", "authority", "risk", "trust", "need", "conflict", "mood", "opportunity", "uncertainty"];
const PAD: [&str; 3] = ["valence", "arousal", "dominance"];

/// One person's bond entries of a wake, merged. The merge rule of every family: the bounds are per wake per target, never per
/// entry. The directions on one target are summed, `up` +1 and `down` -1, and the sum is clamped to one step, so two `up`
/// move it once and an `up` with a `down` cancel; a feeling named twice takes its largest strength and rises once; a stance or
/// value changes once a wake (`self_changes`). The last valid kind and summary win.
struct Wake {
    person: String,
    signs: [Option<f64>; 3],
    kind: Option<String>,
    summary: Option<(String, String)>,
}

/// A state under change: the one working copy, and what is said of it.
struct Commit<'a> {
    state: Value,
    now: DateTime<Utc>,
    stamp: Value,
    key: &'a str,
    heard: &'a Heard,
    applied: Applied,
    /// How many ids this wake has made, so each is `{key}-<letter><n>`.
    made: usize,
    /// Stances and values changed this wake, together.
    self_changes: usize,
}

/// The one applier: her state with one wake's deltas applied, and what was done. `key` names the wake and each item it makes is
/// `{key}-…`; `now` is the commit's time. Nothing it does can break a bound; whether the result is a document a put accepts is
/// the caller's to check (`huginn_mind::persona::validate_document`) before it puts.
pub(crate) fn apply(state: &Value, deltas: &Deltas, heard: &Heard, key: &str, now: DateTime<Utc>) -> (Value, Applied) {
    let mut commit = Commit { state: state.clone(), now, stamp: json!(now.to_rfc3339()), key, heard, applied: Applied::default(), made: 0, self_changes: 0 };
    commit.age();
    let mut moved = BTreeSet::new();
    commit.notes(&deltas.notes);
    commit.people(&deltas.people);
    commit.feelings(&deltas.feeling, &mut moved);
    commit.drives(&deltas.drives);
    commit.selfhood(&deltas.identity);
    commit.intentions(&deltas.intend);
    commit.drift(&moved);
    (commit.state, commit.applied)
}

impl Commit<'_> {
    fn refuse(&mut self, family: &str, item: impl Serialize, why: Why) {
        self.applied.refused.push(json!({ "family": family, "item": item, "reason": why }));
    }

    fn change(&mut self, family: &str, what: &str, id: &str) {
        self.applied.changes.push(json!({ "family": family, "change": what, "id": id }));
    }

    fn next_id(&mut self, letter: char) -> String {
        self.made += 1;
        format!("{}-{letter}{}", self.key, self.made)
    }

    /// The array at `path` in her state, made when it is not there.
    fn list(&mut self, path: &[&str]) -> &mut Vec<Value> {
        let mut at = &mut self.state;
        for part in path {
            if !at[*part].is_object() && !at[*part].is_array() {
                at[*part] = json!({});
            }
            at = &mut at[*part];
        }
        if !at.is_array() {
            *at = json!([]);
        }
        at.as_array_mut().expect("made an array")
    }

    /// A kept text, trimmed, or the reason it is not kept.
    fn kept(&self, text: &str) -> Result<String, Why> {
        let text = text.trim();
        if text.is_empty() {
            Err(Why::Empty)
        } else if text.len() > MEMORY_BYTES {
            Err(Why::Long)
        } else if quotes(text, &self.heard.lines) {
            Err(Why::Echo)
        } else {
            Ok(text.to_owned())
        }
    }

    /// A label or id she keeps that is not a sentence (a note's `about`, an intention's target): refused when over `MEMORY_BYTES`
    /// or carrying someone's words, like every kept text (I16.7).
    fn clean(&self, text: &str) -> Result<(), Why> {
        if text.len() > MEMORY_BYTES {
            Err(Why::Long)
        } else if quotes(text, &self.heard.lines) {
            Err(Why::Echo)
        } else {
            Ok(())
        }
    }

    fn self_id(&self) -> Value {
        self.state["personaId"].clone()
    }

    /// What passing time does, whatever the Interpreter said: resolved notes and retired intentions past their keep are removed,
    /// feelings decay and the faded are removed, reads cool and retire, needs and pressures cool into resolved, intentions
    /// past their expiry retire.
    fn age(&mut self) {
        let now = self.now;
        let kept_until = now - Duration::days(RESOLVED_KEPT_DAYS);
        let stamp = self.stamp.clone();
        let mut pruned = 0;
        for path in [["thoughtMemory", "shortTerm"], ["thoughtMemory", "incubation"]] {
            if at_mut(&mut self.state, &path).is_some_and(|list| list.is_array()) {
                let entries = self.list(&path);
                // One resolved with no time (an outside put) is stamped at the first commit that sees it.
                for entry in entries.iter_mut().filter(|entry| entry["status"] == "resolved" && when(entry).is_none()) {
                    entry["updatedAt"] = stamp.clone();
                }
                let before = entries.len();
                entries.retain(|entry| entry["status"] != "resolved" || when(entry).is_none_or(|at| at > kept_until));
                pruned += before - entries.len();
            }
        }
        if at_mut(&mut self.state, &["candidateActions", "actions"]).is_some_and(|list| list.is_array()) {
            let actions = self.list(&["candidateActions", "actions"]);
            for action in actions.iter_mut().filter(|action| is_intention(action) && action["status"] == "active") {
                if action["expiresAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).is_some_and(|at| at <= now) {
                    action["status"] = json!("retired");
                    action["readiness"] = json!("expired");
                    action["updatedAt"] = stamp.clone();
                }
            }
            let before = actions.len();
            actions.retain(|action| !is_intention(action) || action["status"] != "retired" || when(action).is_none_or(|at| at > kept_until));
            pruned += before - actions.len();
        }
        if at_mut(&mut self.state, &["affect", "moodDimensions"]).is_some_and(|list| list.is_array()) {
            let feelings = self.list(&["affect", "moodDimensions"]);
            for feeling in feelings.iter_mut() {
                if let (Some(value), Some(since)) = (feeling["value"].as_f64(), when(feeling)) {
                    feeling["value"] = json!(decayed(value, (now - since).num_milliseconds() as f64 / 3_600_000.0));
                    feeling["updatedAt"] = stamp.clone();
                }
            }
            let before = feelings.len();
            feelings.retain(|feeling| feeling["value"].as_f64().is_none_or(|value| value >= FEELING_FLOOR));
            pruned += before - feelings.len();
        }
        if at_mut(&mut self.state, &["affect", "statusReads"]).is_some_and(|list| list.is_array()) {
            for read in self.list(&["affect", "statusReads"]).iter_mut().filter(|read| matches!(read["status"].as_str(), Some("active" | "cooling"))) {
                let idle = when(read).map_or(Duration::zero(), |at| now - at);
                if idle >= Duration::days(READ_RETIRES_DAYS) {
                    read["status"] = json!("retired");
                } else if idle >= Duration::days(READ_COOLS_DAYS) {
                    read["status"] = json!("cooling");
                }
            }
        }
        for path in [["affect", "needs"], ["agencyPressure", "pressures"]] {
            if at_mut(&mut self.state, &path).is_some_and(|list| list.is_array()) {
                for item in self.list(&path).iter_mut().filter(|item| item["status"] == "cooling") {
                    if when(item).is_some_and(|at| now - at >= Duration::days(DRIVE_RESOLVES_DAYS)) {
                        item["status"] = json!("resolved");
                    }
                }
            }
        }
        self.applied.pruned = pruned;
    }

    fn notes(&mut self, notes: &Notes) {
        let heard = self.heard;
        let mut kept = 0;
        for note in &notes.remember {
            let text = if kept >= NOTES_MAX { Err(Why::OverBound) } else { self.kept(&note.text).and_then(|text| note.about.iter().try_for_each(|id| self.clean(id)).map(|()| text)) };
            let text = match text {
                Ok(text) => text,
                Err(why) => {
                    self.refuse("notes", &note.text, why);
                    continue;
                }
            };
            kept += 1;
            let about: Vec<String> = note.about.iter().map(|id| heard.key_of(id)).collect();
            let target = match (about.first(), &heard.room) {
                (Some(person), _) => json!({ "kind": "person", "id": person }),
                (None, Some(room)) => json!({ "kind": "room", "id": room }),
                (None, None) => json!({ "kind": "self", "id": self.self_id() }),
            };
            let tags: Vec<String> = heard.room.iter().map(|room| format!("room:{room}")).chain(about.iter().map(|id| format!("about:{id}"))).chain(note.private.then(|| "private".to_owned())).collect();
            let id = self.next_id('m');
            let entry = json!({ "id": id, "status": "active", "target": target, "summary": text, "tension": "", "actionImplication": "", "intensity": note.importance.unwrap_or(0.5).clamp(0.0, 1.0), "createdAt": self.stamp, "updatedAt": self.stamp, "tags": tags });
            self.list(&["thoughtMemory", "shortTerm"]).push(entry);
            self.change("notes", "remembered", &id);
        }
        for wonder in &notes.wonder {
            let text = if kept >= NOTES_MAX { Err(Why::OverBound) } else { self.kept(&wonder.text).and_then(|text| wonder.about.iter().try_for_each(|id| self.clean(id)).map(|()| text)) };
            let text = match text {
                Ok(text) => text,
                Err(why) => {
                    self.refuse("notes", &wonder.text, why);
                    continue;
                }
            };
            kept += 1;
            let about: Vec<String> = wonder.about.iter().map(|id| heard.key_of(id)).collect();
            let target = about.first().map_or_else(|| json!({ "kind": "self", "id": self.self_id() }), |person| json!({ "kind": "person", "id": person }));
            let id = self.next_id('w');
            let entry = json!({ "id": id, "status": "active", "target": target, "summary": text, "question": text, "tension": "", "actionImplication": "", "createdAt": self.stamp, "updatedAt": self.stamp, "tags": about.iter().map(|id| format!("about:{id}")).collect::<Vec<_>>() });
            self.list(&["thoughtMemory", "incubation"]).push(entry);
            self.change("notes", "wondered", &id);
        }
        let mut settled = 0;
        for settle in &notes.settle {
            let item = json!({ "id": settle.id, "into": settle.into });
            if settled >= SETTLES_MAX {
                self.refuse("notes", item, Why::OverBound);
                continue;
            }
            let (id, stamp) = (settle.id.as_str(), self.stamp.clone());
            let done = match settle.into.as_str() {
                "resolved" => ["shortTerm", "incubation"]
                    .into_iter()
                    .find_map(|list| {
                        self.list(&["thoughtMemory", list]).iter_mut().find(|entry| entry["id"] == id && entry["status"] != "resolved").map(|entry| {
                            entry["status"] = json!("resolved");
                            entry["updatedAt"] = stamp.clone();
                        })
                    })
                    .map(|()| "resolved"),
                "memory" => {
                    let taken = ["shortTerm", "incubation"].into_iter().find_map(|list| {
                        let entries = self.list(&["thoughtMemory", list]);
                        entries.iter().position(|entry| entry["id"] == id && entry["status"] != "resolved").map(|at| entries.remove(at))
                    });
                    taken.map(|mut entry| {
                        entry["status"] = json!("crystallized");
                        entry["updatedAt"] = stamp.clone();
                        self.list(&["thoughtMemory", "memories"]).push(entry);
                        "crystallized"
                    })
                }
                _ => {
                    self.refuse("notes", item, Why::NotNamed);
                    continue;
                }
            };
            match done {
                Some(what) => {
                    settled += 1;
                    self.change("notes", what, id);
                }
                None => self.refuse("notes", item, Why::UnknownId),
            }
        }
    }

    fn people(&mut self, people: &Personal) {
        let heard = self.heard;
        // Each person's entries are merged first: the bounds are per wake per person, never per entry (`Wake`).
        let mut wakes: Vec<Wake> = Vec::new();
        for delta in &people.bonds {
            let person = heard.key_of(&delta.person);
            let item = json!({ "person": person });
            let known = self.list(&["affect", "socialBonds"]).iter().any(|bond| bond["object"]["kind"] == "person" && bond["object"]["id"].as_str().is_some_and(|id| heard.key_of(id) == person));
            if !known && !heard.people.contains(&person) {
                self.refuse("people", item, Why::UnknownPerson);
                continue;
            }
            let kind = match delta.kind.as_deref() {
                Some(kind) if BOND_KINDS.contains(&kind) => Some(kind.to_owned()),
                Some(_) => {
                    self.refuse("people", item, Why::NotNamed);
                    continue;
                }
                None => None,
            };
            let at = match wakes.iter().position(|wake| wake.person == person) {
                Some(at) => at,
                None => {
                    wakes.push(Wake { person: person.clone(), signs: [None; 3], kind: None, summary: None });
                    wakes.len() - 1
                }
            };
            for (slot, word) in [&delta.trust, &delta.tension, &delta.closeness].into_iter().enumerate() {
                if let Some(word) = word {
                    match heading(word) {
                        Some(sign) => wakes[at].signs[slot] = Some(wakes[at].signs[slot].unwrap_or(0.0) + sign),
                        None => self.refuse("people", json!({ "person": person, "direction": word }), Why::NotNamed),
                    }
                }
            }
            let text = |text: &Option<String>| text.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
            let summary = match (text(&delta.summary), text(&delta.why)) {
                (None, _) => Ok(None),
                (Some(_), None) => Err(Why::Unexplained),
                (Some(summary), Some(why)) => self.kept(&summary).and_then(|summary| self.kept(&why).map(|why| Some((summary, why)))),
            };
            match summary {
                Ok(Some(summary)) => wakes[at].summary = Some(summary),
                Ok(None) => {}
                Err(why) => self.refuse("people", json!({ "person": person, "summary": delta.summary }), why),
            }
            if kind.is_some() {
                wakes[at].kind = kind;
            }
        }
        for Wake { person, signs, kind, summary } in wakes {
            let item = json!({ "person": person });
            let at = self.list(&["affect", "socialBonds"]).iter().position(|bond| bond["object"]["kind"] == "person" && bond["object"]["id"].as_str().is_some_and(|id| heard.key_of(id) == person));
            let id = self.next_id('b');
            let stamp = self.stamp.clone();
            let Some(at) = at else {
                // A bond is made at the starting values and moved no further in the wake it is made, and with a summary and its why.
                let Some((summary, _)) = summary else {
                    self.refuse("people", item, Why::Empty);
                    continue;
                };
                let (trust, tension, intensity) = NEW_BOND;
                let bond = json!({ "id": id, "status": "active", "subject": { "kind": "self", "id": self.self_id() }, "object": { "kind": "person", "id": person }, "relationshipKind": kind.unwrap_or_else(|| "unknown".into()), "summary": summary, "trust": trust, "tension": tension, "intensity": intensity, "updatedAt": stamp });
                self.list(&["affect", "socialBonds"]).push(bond);
                self.change("people", "bond_made", &id);
                continue;
            };
            let bond = &mut self.list(&["affect", "socialBonds"])[at];
            let mut moved = false;
            for (field, sign) in [("trust", signs[0]), ("tension", signs[1]), ("intensity", signs[2])] {
                if let Some(sign) = sign.map(|sum| sum.clamp(-1.0, 1.0)).filter(|sign| *sign != 0.0) {
                    let before = bond[field].as_f64().unwrap_or(if field == "intensity" { NEW_BOND.2 } else { 0.5 });
                    bond[field] = json!(step(before, sign, BOND_STEP));
                    moved = true;
                }
            }
            if let Some(kind) = &kind {
                moved |= bond["relationshipKind"] != kind.as_str();
                bond["relationshipKind"] = json!(kind);
            }
            if let Some((summary, why)) = summary {
                let evidence = json!({ "id": format!("{id}-e"), "status": "retired", "target": bond["object"], "summary": bond["summary"], "claim": why, "tension": "", "actionImplication": "", "createdAt": bond["updatedAt"], "updatedAt": stamp });
                bond["lastEvidence"] = evidence;
                bond["summary"] = json!(summary);
                moved = true;
            }
            if moved {
                bond["updatedAt"] = stamp;
                let bond_id = bond["id"].as_str().unwrap_or_default().to_owned();
                self.change("people", "bond_moved", &bond_id);
            }
        }
        for delta in &people.reads {
            let person = heard.key_of(&delta.person);
            let item = json!({ "person": person, "kind": delta.kind });
            let at = self.list(&["affect", "statusReads"]).iter().position(|read| read["target"]["id"].as_str().is_some_and(|id| heard.key_of(id) == person) && read["statusKind"] == delta.kind.as_str());
            if !READ_KINDS.contains(&delta.kind.as_str()) {
                self.refuse("people", item, Why::NotNamed);
            } else if at.is_none() && !heard.people.contains(&person) {
                self.refuse("people", item, Why::UnknownPerson);
            } else {
                match self.kept(&delta.summary) {
                    Err(why) => self.refuse("people", item, why),
                    Ok(summary) => {
                        let (stamp, confidence) = (self.stamp.clone(), delta.confidence.unwrap_or(0.5).clamp(0.0, 1.0));
                        let reads = self.list(&["affect", "statusReads"]);
                        let id = at.map_or_else(|| format!("read-{person}-{}", delta.kind), |at| reads[at]["id"].as_str().unwrap_or_default().to_owned());
                        let read = json!({ "id": id, "status": "active", "target": { "kind": "person", "id": person }, "statusKind": delta.kind, "summary": summary, "confidence": confidence, "updatedAt": stamp });
                        match at {
                            Some(at) => reads[at] = read,
                            None => reads.push(read),
                        }
                        self.change("people", "read", &id);
                    }
                }
            }
        }
    }

    fn feelings(&mut self, feeling: &Feeling, moved: &mut BTreeSet<&'static str>) {
        // A feeling named twice is one feeling: it takes the largest strength and the last source, and rises once.
        let mut felt: Vec<(String, f64, String)> = Vec::new();
        for delta in &feeling.feelings {
            let name = delta.name.trim().to_lowercase();
            let about = delta.about.as_deref().map(str::trim).unwrap_or_default();
            let refusal = if name.is_empty() || name.len() > FEELING_NAME_BYTES || !delta.strength.is_finite() {
                Some(if name.len() > FEELING_NAME_BYTES { Why::Long } else { Why::Empty })
            } else {
                self.kept(&name).err().or_else(|| if about.is_empty() { None } else { self.kept(about).err() })
            };
            if let Some(why) = refusal {
                self.refuse("feeling", &delta.name, why);
                continue;
            }
            let strength = delta.strength.clamp(0.0, 1.0);
            match felt.iter_mut().find(|(held, ..)| *held == name) {
                Some(held) => *held = (name, held.1.max(strength), about.to_owned()),
                None => felt.push((name, strength, about.to_owned())),
            }
        }
        for (name, strength, about) in felt {
            let stamp = self.stamp.clone();
            let feelings = self.list(&["affect", "moodDimensions"]);
            let at = feelings.iter().position(|held| held["name"] == name.as_str());
            let held = at.and_then(|at| feelings[at]["value"].as_f64()).unwrap_or(0.0);
            let entry = json!({ "name": name, "value": strength.min(held + FEELING_RISE), "source": about, "updatedAt": stamp });
            match at {
                Some(at) => feelings[at] = entry,
                None => feelings.push(entry),
            }
            self.change("feeling", "felt", &name);
        }
        for (dimension, word) in PAD.into_iter().zip([&feeling.mood.valence, &feeling.mood.arousal, &feeling.mood.dominance]) {
            let Some(word) = word else { continue };
            let Some(sign) = heading(word) else {
                self.refuse("feeling", json!({ "mood": dimension, "direction": word }), Why::NotNamed);
                continue;
            };
            if let Some(trait_) = at_mut(&mut self.state, &["activationProfile", "situationalState", dimension])
                && let (Some(current), Some(plasticity)) = (trait_["currentActivation"].as_f64(), trait_["plasticity"].as_f64())
            {
                trait_["currentActivation"] = json!((current + sign * plasticity * MOOD_MOVE).clamp(0.0, 1.0));
                moved.insert(dimension);
                self.change("feeling", "mood", dimension);
            }
        }
    }

    /// A trait the wake did not move drifts toward its mean by plasticity times `MOOD_DRIFT`, and never past it.
    fn drift(&mut self, moved: &BTreeSet<&'static str>) {
        for dimension in PAD.into_iter().filter(|dimension| !moved.contains(dimension)) {
            if let Some(trait_) = at_mut(&mut self.state, &["activationProfile", "situationalState", dimension])
                && let (Some(current), Some(mean), Some(plasticity)) = (trait_["currentActivation"].as_f64(), trait_["mean"].as_f64(), trait_["plasticity"].as_f64())
            {
                let pull = plasticity * MOOD_DRIFT;
                trait_["currentActivation"] = json!(if current < mean { (current + pull).min(mean) } else { (current - pull).max(mean) });
            }
        }
    }

    fn drives(&mut self, drives: &Drives) {
        for (family, path, ease, deltas) in [("needs", ["affect", "needs"], "met", &drives.needs), ("pressures", ["agencyPressure", "pressures"], "eased", &drives.pressures)] {
            // The entries naming one id are merged: their directions sum and clamp to one step, and any ease cools it.
            let mut merged: Vec<(&str, f64, bool)> = Vec::new();
            for delta in deltas {
                let toward = delta.toward.trim();
                let sign = heading(toward);
                if sign.is_none() && toward != ease {
                    self.refuse(family, json!({ "id": delta.id, "toward": delta.toward }), Why::NotNamed);
                    continue;
                }
                let at = merged.iter().position(|(id, ..)| *id == delta.id).unwrap_or_else(|| {
                    merged.push((&delta.id, 0.0, false));
                    merged.len() - 1
                });
                merged[at].1 += sign.unwrap_or(0.0);
                merged[at].2 |= sign.is_none();
            }
            for (id, sum, eased) in merged {
                let stamp = self.stamp.clone();
                let Some(item) = self.list(&path).iter_mut().find(|item| item["id"] == id) else {
                    self.refuse(family, json!({ "id": id }), Why::UnknownId);
                    continue;
                };
                let sign = sum.clamp(-1.0, 1.0);
                if sign != 0.0 {
                    item["intensity"] = json!(step(item["intensity"].as_f64().unwrap_or(0.5), sign, DRIVE_STEP));
                    if sign > 0.0 {
                        item["status"] = json!("active");
                    }
                }
                if eased {
                    item["status"] = json!("cooling");
                }
                if sign != 0.0 || eased {
                    item["updatedAt"] = stamp;
                    self.change(family, if eased { ease } else if sign > 0.0 { "up" } else { "down" }, id);
                }
            }
        }
    }

    fn selfhood(&mut self, selfhood: &Selfhood) {
        for stance in &selfhood.stances {
            if self.self_changes >= 1 {
                self.refuse("self", &stance.summary, Why::OverBound);
                continue;
            }
            let (principle, summary) = match (self.kept(&stance.principle), self.kept(&stance.summary)) {
                (Ok(principle), Ok(summary)) => (principle, summary),
                (Err(why), _) | (_, Err(why)) => {
                    self.refuse("self", &stance.summary, why);
                    continue;
                }
            };
            let stamp = self.stamp.clone();
            let id = match &stance.id {
                Some(id) => {
                    let Some(held) = self.list(&["affect", "doctrineStances"]).iter_mut().find(|held| held["id"] == id.as_str()) else {
                        self.refuse("self", id, Why::UnknownId);
                        continue;
                    };
                    held["principle"] = json!(principle);
                    held["summary"] = json!(summary);
                    held["updatedAt"] = stamp;
                    id.clone()
                }
                None => {
                    let id = self.next_id('s');
                    let target = json!({ "kind": "self", "id": self.self_id() });
                    self.list(&["affect", "doctrineStances"]).push(json!({ "id": id, "status": "active", "target": target, "stanceKind": "contextual", "principle": principle, "summary": summary, "actionImplication": "", "intensity": 0.5, "updatedAt": stamp }));
                    id
                }
            };
            self.self_changes += 1;
            self.change("self", "stance", &id);
        }
        let identity = &selfhood.identity;
        let presentation = &identity.presentation;
        let wants = [&identity.public_name, &identity.public_description, &presentation.voice_summary, &presentation.pronouns].iter().any(|field| field.is_some()) || !identity.values.is_empty();
        if wants && !self.heard.identity_visible {
            self.refuse("self", "identity", Why::NoReviewRoom);
            return;
        }
        for (field, text) in [("publicName", &identity.public_name), ("publicDescription", &identity.public_description)] {
            let Some(text) = text else { continue };
            match self.kept(text) {
                Err(why) => self.refuse("self", field, why),
                Ok(text) if self.state[field] == text.as_str() => {}
                Ok(text) => {
                    let before = std::mem::replace(&mut self.state[field], json!(text));
                    self.identity(field, before, json!(text));
                }
            }
        }
        for (field, text) in [("voiceSummary", &presentation.voice_summary), ("pronouns", &presentation.pronouns)] {
            let Some(text) = text else { continue };
            match self.kept(text) {
                Err(why) => self.refuse("self", field, why),
                Ok(text) if self.state["presentation"][field] == text.as_str() => {}
                Ok(text) => {
                    let before = std::mem::replace(&mut self.state["presentation"][field], json!(text));
                    self.identity("presentation", json!({ field: before }), json!({ field: text }));
                }
            }
        }
        for value in &identity.values {
            if self.self_changes >= 1 {
                self.refuse("self", &value.label, Why::OverBound);
                continue;
            }
            let (label, summary) = match (self.kept(&value.label), self.kept(&value.summary)) {
                (Ok(label), Ok(summary)) => (label, summary),
                (Err(why), _) | (_, Err(why)) => {
                    self.refuse("self", &value.label, why);
                    continue;
                }
            };
            let id = value.id.clone().unwrap_or_else(|| slug(&label));
            let values = self.list(&["values"]);
            let at = values.iter().position(|held| held["id"] == id.as_str());
            if at.is_none() && value.id.is_some() {
                self.refuse("self", &id, Why::UnknownId);
                continue;
            }
            let before = at.map_or(Value::Null, |at| values[at].clone());
            let priority = value.priority.or_else(|| before["priority"].as_f64()).unwrap_or(0.5).clamp(0.0, 1.0);
            let after = json!({ "id": id, "label": label, "summary": summary, "priority": priority });
            match at {
                Some(at) => values[at] = after.clone(),
                None => values.push(after.clone()),
            }
            self.self_changes += 1;
            self.identity("values", before, after);
        }
    }

    fn identity(&mut self, field: &str, before: Value, after: Value) {
        self.change("self", "identity", field);
        self.applied.identity.push(IdentityDiff { field: field.to_owned(), before, after });
    }

    fn intentions(&mut self, intend: &Intend) {
        // Ready and drop come first, so the list an add checks for its words is the list the batch leaves: dropping an intention and
        // adding it again in the same words retires the old one and opens a fresh one.
        let stamp = self.stamp.clone();
        for (ready, ids) in [(true, &intend.ready), (false, &intend.drop)] {
            for id in ids {
                let Some(action) = self.list(&["candidateActions", "actions"]).iter_mut().find(|action| action["id"] == id.as_str() && is_intention(action) && action["status"] == "active") else {
                    self.refuse("intend", id, Why::UnknownId);
                    continue;
                };
                if ready {
                    action["readiness"] = json!("ready");
                } else {
                    action["status"] = json!("retired");
                    action["readiness"] = json!("expired");
                }
                action["updatedAt"] = stamp.clone();
                self.change("intend", if ready { "ready" } else { "dropped" }, id);
            }
        }
        let mut added = 0;
        for intention in &intend.add {
            let item = json!({ "summary": intention.summary });
            let summary = if added >= INTENTIONS_MAX {
                Err(Why::OverBound)
            } else if !(1..=INTENTION_HOURS_MAX).contains(&intention.expires_in_hours) {
                Err(Why::BadExpiry)
            } else {
                self.kept(&intention.summary).and_then(|summary| intention.target.as_deref().map_or(Ok(()), |label| self.clean(label)).map(|()| summary))
            };
            let readiness = match intention.readiness.as_deref() {
                Some("later") | None => "waiting",
                Some("ready") => "ready",
                Some(_) => {
                    self.refuse("intend", item, Why::NotNamed);
                    continue;
                }
            };
            let summary = match summary {
                Ok(summary) => summary,
                Err(why) => {
                    self.refuse("intend", item, why);
                    continue;
                }
            };
            // The one duplicate the code can tell without reading meaning: the same words as an open intention. A rewording is the model's to catch.
            let same = |text: &str| text.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
            let wanted = same(&summary);
            let open = self.list(&["candidateActions", "actions"]).iter().find(|action| is_intention(action) && action["status"] == "active" && same(action["summary"].as_str().unwrap_or_default()) == wanted).map(|action| (action["id"].as_str().unwrap_or_default().to_owned(), action["readiness"] == "waiting"));
            if let Some((id, waiting)) = open {
                // The same words name the open intention: marked ready, the add makes that one ready rather than being lost.
                if waiting && readiness == "ready" {
                    if let Some(action) = self.list(&["candidateActions", "actions"]).iter_mut().find(|action| action["id"] == id.as_str()) {
                        action["readiness"] = json!("ready");
                        action["updatedAt"] = stamp.clone();
                    }
                    self.change("intend", "ready", &id);
                } else {
                    self.refuse("intend", item, Why::Duplicate);
                }
                continue;
            }
            added += 1;
            let id = self.next_id('i');
            let target = match intention.target.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
                Some(label) => json!({ "kind": "concept", "id": slug(label), "label": label }),
                None => json!({ "kind": "self", "id": self.self_id() }),
            };
            let expires = (self.now + Duration::hours(intention.expires_in_hours)).to_rfc3339();
            let action = json!({ "id": id, "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": readiness, "riskLevel": "low", "target": target, "summary": summary, "urgency": intention.urgency.unwrap_or(0.5).clamp(0.0, 1.0), "createdAt": self.stamp, "updatedAt": self.stamp, "expiresAt": expires });
            self.list(&["candidateActions", "actions"]).push(action);
            self.change("intend", "added", &id);
        }
    }
}

#[cfg(test)]
mod tests;
