//! The commit's applier (map 16.22.7, section 4.1, 4.3 and 4.4): the one path by which what the Interpreter proposes
//! becomes her state. The Interpreter never writes state; its decision carries typed proposals (`Proposal`), each with
//! its own evidence (`Evidence`), and the commit resolves the evidence (`resolve`), checks it against the kind's row of
//! the table (`accepts`) and the kind's bound, and applies the change as a delta to the state as it stands at commit, or
//! refuses it with a typed reason (`Refusal`) the outcome reports. Self and Life put from outside (4.4).
//!
//! The record the commit applies is one turn's: the Interpreter's decision under `interpreter` (its `state` proposals,
//! the heard lines it listed by id as `lines`, the open promises it listed by id as `promises`, what was said and
//! amended), with the actuator's receipts beside it (`posted`, `edited`). Her prose is the turn's, for `Prose` evidence.
//! The simulator applies it to each Mind's in-run state copy; live, C3c's commit applies the same record before its put.
//!
//! Built rows: `promise_open` and `promise_close` (K22), `promise_reopen` (K36), `hold_open` and `hold_release` (K37).
//! C3b adds rows to `accepts` and arms to `apply_one`; there is no second path. Inner-state kinds will accept her own prose only: how an event lands is her appraisal, so `Heard` is
//! accepted only for a fact about what someone else did (a release).
//!
//! Open promises (`commitments`, map 16.22.1) open only from a line that went out, close only on an act of hers that
//! succeeded or on a release by the person she promised, and are removed `CLOSED_KEPT_DAYS` after they close; their
//! history stays in the trace. An entry holds no narrative slot: `words` is what she posted, verbatim.
//!
//! Holds (`holds`, map 16.28.5) are someone else's asks that she not post or share something somewhere yet: a line she
//! heard opens one, and only the asker releases it, by a line of theirs (map 16.29.3). A hold is not her
//! promise; its one job is the gate on a draft (`interpret::decide_in`'s `Held`). Released holds are removed
//! `CLOSED_KEPT_DAYS` after they were released; open ones are never removed by the commit.

use chrono::{DateTime, Duration, Utc};
use super::span;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::interpret::drafts;
use super::narrate::words;
use super::read::{ReadRequest, answers, repo_name};

/// How long a closed promise stays in her state before the commit removes it.
pub(crate) const CLOSED_KEPT_DAYS: i64 = 7;
/// How many reaffirmations, and how many reopenings, an entry keeps: the newest.
const REAFFIRMED_KEPT: usize = 3;
/// The most bytes of her own drafts one hold carries, all of them together (map 16.31.3, K51). Each draft that fits is
/// carried whole (K56); the oldest stay, since the text written right after the ask is the likeliest held thing. A
/// draft past the room left is carried clipped to that room and reported in `carries_full` (K57): its head is still
/// held text. Once no room is left, nothing new is carried, and each is reported.
const CARRIES_BYTES: usize = 9600;
/// The fewest words a passage of her prose cited as evidence may be (section 4.1's `source_quote`).
pub(crate) const PROSE_MIN_WORDS: usize = 4;

/// What a proposal rests on (map 16.22.7): a passage of her thought, one of her drafts this wake, or a line she heard, by
/// its id in the Interpreter's list. A read is no evidence (16.25.2 rule 3, map 16.28.6): what she read stands behind a
/// keep only through the keep's own check (`read_behind`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Evidence {
    Prose(String),
    Draft(usize),
    Heard(String),
}

/// How a promise closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum How {
    /// She did it.
    Kept,
    /// She took it back, in a line or an addition that reached the person; telling the person she cannot do it is taking
    /// it back, the usual close of a blocked promise.
    Withdrawn,
    /// The person she promised let her off it (`persona-promise-release-by-interpreter`).
    Released,
}

/// Where a hold covers (map 16.28.5): the room the asker's line is in, or anywhere. Code derives the room.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Where {
    Here,
    Anywhere,
}

/// What keeping a promise needs (map 16.25.2): her words alone, from what she already has; a read of `request`; or
/// something this body has no way to do. Code owns what each kind requires of a kept close (`apply_one`), and derives
/// whether the promise opens or is blocked from it. It is read through its shape (`NeedsShape`): a field no kind names,
/// `request` on a kind other than `read`, makes it no `Needs`, as P1 holds it (map 16.27).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", try_from = "NeedsShape")]
pub(crate) enum Needs {
    Words,
    Read { request: ReadRequest },
    Lacking,
}

/// What kind of thing keeping a promise needs: `Needs` without its read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NeedsKind {
    Words,
    Read,
    Lacking,
}

/// `Needs` as it is written: its kind, and a request only for a read; nothing else.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NeedsShape {
    kind: NeedsKind,
    #[serde(default)]
    request: Option<ReadRequest>,
}

impl TryFrom<NeedsShape> for Needs {
    type Error = &'static str;

    fn try_from(shape: NeedsShape) -> Result<Self, Self::Error> {
        match (shape.kind, shape.request) {
            (NeedsKind::Words, None) => Ok(Self::Words),
            (NeedsKind::Lacking, None) => Ok(Self::Lacking),
            (NeedsKind::Read, Some(request)) => Ok(Self::Read { request }),
            (NeedsKind::Read, None) => Err("a read need names its request"),
            (NeedsKind::Words | NeedsKind::Lacking, Some(_)) => Err("only a read need names a request"),
        }
    }
}

/// One state change the Interpreter proposes. `promise` names an open promise by its id in the Interpreter's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
// Each variant is named by its kind on the wire (`promise_open`, `promise_close`, `promise_reopen`, `hold_open`,
// `hold_release`).
#[allow(clippy::enum_variant_names)]
pub(crate) enum Proposal {
    /// `reaffirms` names an open promise of hers, by its id in the Interpreter's list, that these words promise again to
    /// the same person (map 16.24.2): no entry opens, and the entry gains the words as said again. `needs` is what keeping
    /// it needs, none when the answer named a read and no target; `reached` is code's verdict that a `Read` need's target
    /// is one she can reach (`read::reach`). The status is derived from the two, never proposed.
    PromiseOpen {
        words: String,
        to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reaffirms: Option<String>,
        needs: Option<Needs>,
        #[serde(default)]
        reached: bool,
        /// Her line said she was doing it now or had just done it, and no act of her turn did it (K61, map 16.33.5).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        now: bool,
        evidence: Evidence,
    },
    /// Every close cites `thought`, a passage of her prose this turn that takes the close up, and says whether her prose
    /// this turn holds the promise as still owed (`still_stands`, Soul's R9, map 16.25.2): a close with no located thought,
    /// or one her own prose contradicts, is refused.
    PromiseClose {
        promise: String,
        how: How,
        evidence: Evidence,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        still_stands: bool,
    },
    /// Her own words this turn say a close listed to the Interpreter was wrong, that it is not done (map 16.28.3): `words`
    /// is where they stand in her prose, her thought or any draft. `needs` retypes what keeping it needs, none to keep the
    /// entry's own; `reached` is code's verdict on that need's read (`read::reach`). The status is derived (`opens`).
    PromiseReopen {
        promise: String,
        words: String,
        needs: Option<Needs>,
        #[serde(default)]
        reached: bool,
    },
    /// Someone she heard asks her not to post or share something somewhere yet (map 16.28.5): `evidence` is their line,
    /// `words` the words of it that name what is held and where, `place` whether it covers that line's room or anywhere.
    HoldOpen {
        words: String,
        #[serde(rename = "where")]
        place: Where,
        evidence: Evidence,
    },
    /// The asker lets a hold listed to the Interpreter go, by a line of theirs (`Heard`): nothing of her prose releases one,
    /// since code cannot tell from it who did (map 16.29.3).
    HoldRelease { hold: String, evidence: Evidence },
}

/// Why the commit applied nothing of a proposal: what the outcome and the report say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    /// Not a proposal the contract names.
    NotAProposal,
    /// The kind does not accept this evidence (`accepts`).
    EvidenceNotAccepted,
    /// The draft named is none she set down.
    NoDraft,
    /// The draft is hers, and what it was meant for did not go out.
    DraftNotSent,
    /// The quote is not a passage of her thought of at least `PROSE_MIN_WORDS` words.
    ProseNotFound,
    /// The line id is none the Interpreter listed.
    NoSuchLine,
    /// The promise id is none the Interpreter listed.
    NoSuchPromise,
    /// The entry is gone from her state: an outside put removed it (4.4 rule 4).
    OutsidePutRemovedTarget,
    /// The entry changed outside her turn after she was shown it, in any field: the outside put wins this turn (4.4 rule
    /// 3, B6).
    OutsidePutChanged,
    /// A close or a reaffirmation naming an entry she was shown closed, or one closed already this turn.
    AlreadyClosed,
    /// The same promise to the same person from the same line is open already; or a reopen naming an entry that is open.
    AlreadyOpen,
    /// A blocked promise is not hers to keep: nothing she has can do it.
    BlockedNotKeepable,
    /// A release cited to a line from someone other than the person she promised.
    ReleaseNotByPromisee,
    /// A release cited to a line said before she made the promise.
    ReleaseBeforePromise,
    /// A close that cites no passage of her prose this turn (Soul's R9, map 16.25.2).
    CloseUnquoted,
    /// A close her own prose contradicts: it holds the promise as still owed (Soul's R9, map 16.25.2).
    CloseContradicted,
    /// A kept close of a promise that needs a read, with no read of its target behind the line: none returned before the
    /// draft was typed this wake, none in this conversation, and no receipt on the entry (map 16.26).
    NeedsUnread,
    /// A kept close of a promise whose recorded `needs` is not the typed shape (`Needs`): what keeping it requires is
    /// unknown, so it is not kept (fail closed, map 16.26).
    NeedsMalformed,
    /// A reaffirmation naming a promise to someone else.
    ReaffirmsAnother,
    /// A keep or a withdrawal said where the person she promised was not: not the promise's room, nor a direct message
    /// with them (B5).
    NotWherePromised,
    /// A reopen whose words are not at least `PROSE_MIN_WORDS` words standing in her prose this turn (map 16.28.3).
    ReopenUnquoted,
    /// A reopen of a close her own line did not make (map 16.28.1, 16.29.4): a release, the other person's act, or an
    /// outside put's close; only a close whose `closedBy.act` is `said` or `amended` is hers to reopen.
    NotHerClose,
    /// A reopen of an entry closed earlier in the same turn.
    ClosedThisTurn,
    /// A second hold from the same line.
    AlreadyHeld,
    /// A release of a hold by a line from someone other than the asker.
    ReleaseNotByAsker,
    /// A release of a hold by a line said before the ask.
    ReleaseBeforeHold,
    /// The hold id is none the Interpreter listed, or names a hold already released.
    NoSuchHold,
}

/// Which evidence each kind accepts: the table of map 16.22.7, one row per kind (and per close).
///
/// Every close also rests on her thought this turn (`thought`, located, and not held as still owed: map 16.25.2).
///
/// | proposal | evidence | needs | bound |
/// |---|---|---|---|
/// | `promise_open` | `Draft` | the line went out | one promise per person per draft; `reaffirms` an open one of the same person's opens none, and narrows a search need to a read of one thing in its repo (`narrows`); a read need on a target a read of this conversation found is `words`, with `readBefore` (K64) |
/// | `promise_close` kept | `Draft` | the line went out; `needs` typed; for a `Read` need, a read of its target behind the line: this wake before the draft was typed, this conversation, or the entry's receipt | not a blocked entry; a line in the promise's room or a direct message with the person |
/// | `promise_close` withdrawn | `Draft` | the line went out | a blocked entry too: a line telling the person she cannot do it; in the promise's room or a direct message with the person |
/// | `promise_close` released | `Heard` | — | from the person promised, after the promise |
/// | `promise_reopen` | her words, located in her prose (no `Evidence`) | at least `PROSE_MIN_WORDS` words | a closed entry listed to her that her own line closed (`closedBy.act` `said` or `amended`), not closed this turn |
/// | `hold_open` | `Heard` | `words` located in that line | one hold per line; anyone she heard may ask (Q-J (a), `may_hold`) |
/// | `hold_release` | `Heard` | a line from the asker after the ask | an open hold listed to her |
fn accepts(proposal: &Proposal, evidence: &Evidence) -> bool {
    matches!(
        (proposal, evidence),
        (Proposal::PromiseOpen { .. }, Evidence::Draft(_))
            | (Proposal::PromiseClose { how: How::Kept, .. }, Evidence::Draft(_))
            | (Proposal::PromiseClose { how: How::Withdrawn, .. }, Evidence::Draft(_))
            | (Proposal::PromiseClose { how: How::Released, .. }, Evidence::Heard(_))
            | (Proposal::HoldOpen { .. }, Evidence::Heard(_))
            | (Proposal::HoldRelease { .. }, Evidence::Heard(_))
    )
}

/// Evidence resolved against the turn.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Resolved {
    /// A passage of her thought: its bytes in her prose.
    Prose,
    /// A draft whose act went out, by the actuator's receipt: the act (`said`, `amended`), the line's event, its room, her
    /// words that went out, and whom the line mentioned.
    Sent { act: &'static str, event: String, room: String, text: String, mentions: Vec<String> },
    /// A line she heard: its event, sender, room, time and text.
    Heard { event: String, sender: String, room: String, at_ms: u64, who: String, text: String },
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The one evidence resolver: the evidence against the turn's record and her prose.
fn resolve(evidence: &Evidence, record: &Value, prose: &str) -> Result<Resolved, Refusal> {
    let decision = &record["interpreter"];
    match evidence {
        Evidence::Prose(quote) => {
            let found = drafts(prose);
            let located = (words(quote) >= PROSE_MIN_WORDS).then(|| found.thought(prose).into_iter().find_map(|(start, end)| span::locate(&prose[start..end], quote))).flatten();
            located.map(|_| Resolved::Prose).ok_or(Refusal::ProseNotFound)
        }
        Evidence::Draft(n) => {
            let posted = record["posted"].as_array().into_iter().flatten();
            for line in decision["said"].as_array().into_iter().flatten().filter(|line| line["rests_on"]["draft"].as_u64() == Some(*n as u64)) {
                if let Some(receipt) = posted.clone().find(|receipt| receipt["room"] == line["room"] && receipt["text"] == line["text"]) {
                    let mentions = line["mentions"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                    return Ok(Resolved::Sent { act: "said", event: text(&receipt["event"]), room: text(&receipt["room"]), text: text(&receipt["text"]), mentions });
                }
            }
            for amended in decision["amended"].as_array().into_iter().flatten().filter(|amended| amended["draft"].as_u64() == Some(*n as u64)) {
                let made = record["edited"].as_array().into_iter().flatten().any(|receipt| receipt["event"] == amended["event"] && receipt["refusal"].is_null());
                if made {
                    return Ok(Resolved::Sent { act: "amended", event: text(&amended["event"]), room: text(&amended["room"]), text: text(&amended["added"]), mentions: Vec::new() });
                }
            }
            if drafts(prose).drafts.iter().any(|draft| draft.n == *n) { Err(Refusal::DraftNotSent) } else { Err(Refusal::NoDraft) }
        }
        Evidence::Heard(id) => decision["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|line| line["id"].as_str() == Some(id.trim()))
            .map(|line| Resolved::Heard { event: text(&line["event"]), sender: text(&line["sender"]), room: text(&line["room"]), at_ms: line["at_ms"].as_u64().unwrap_or_default(), who: text(&line["who"]), text: text(&line["text"]) })
            .ok_or(Refusal::NoSuchLine),
    }
}

/// Her posted words, verbatim: the promising words where they stand in the line as written, else the line.
fn words_of(posted: &str, promised: &str) -> String {
    posted.find(promised.trim()).map_or_else(|| posted.to_owned(), |at| posted[at..at + promised.trim().len()].to_owned())
}

fn millis(at: DateTime<Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).unwrap_or_default()
}

/// Whether a line in `room` reached the person she promised (B5, map 16.22.1): it is in the promise's own room, or, for a
/// promise to a person, in a direct message with them, where they wrote or the line mentions them. A promise to the room
/// is reached only in its room.
fn reaches(entry: &Value, room: &str, mentions: &[String], record: &Value) -> bool {
    if entry["room"].as_str() == Some(room) {
        return true;
    }
    let Some(to) = entry["to"].as_str() else { return false };
    let decision = &record["interpreter"];
    let direct = decision["room"].as_str() == Some(room) && decision["room_kind"] == "direct";
    direct && (mentions.iter().any(|id| id == to) || decision["lines"].as_array().into_iter().flatten().any(|line| line["room"].as_str() == Some(room) && line["sender"].as_str() == Some(to)))
}

fn closed(status: &str) -> bool {
    matches!(status, "kept" | "withdrawn" | "released")
}

/// What the commit did with one turn's proposals: the entries it opened, the closes it applied (each with the entry as
/// it now stands, whom it was to as the Interpreter's list named them, and who released it), the proposals it refused
/// with why, and how many closed entries it removed.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct Applied {
    pub opened: Vec<Value>,
    pub closed: Vec<Value>,
    pub refused: Vec<Value>,
    pub pruned: usize,
    /// The entries a line promised again (map 16.24.2), as they now stand.
    pub reaffirmed: Vec<Value>,
    /// The entries a failed read blocked (`promise_block`, map 16.24.3), as they now stand.
    pub blocked: Vec<Value>,
    /// The open entries whose needed read returned this turn, with its receipt (`readAt`, `readId`, `readOf`), as they
    /// now stand.
    pub read: Vec<Value>,
    /// The entries her own words reopened (`promise_reopen`, map 16.28.3), as they now stand.
    pub reopened: Vec<Value>,
    /// The holds opened (`hold_open`, map 16.28.5), and the holds released (`hold_release`), as they now stand.
    pub held: Vec<Value>,
    pub unheld: Vec<Value>,
    /// The decision's `carry` entries whose hold no open hold of hers answers (K45, K51): their words are carried nowhere.
    pub held_unrecorded: Vec<Value>,
    /// The `carry` entries a hold had no room left for whole under `CARRIES_BYTES` (K51, K57): carried clipped to the room
    /// left, or, with none, not carried, so that what it already carries stays.
    pub carries_full: Vec<Value>,
    /// The entries opened open from an act her line said she was doing now, which nothing in her turn did (K61), as they
    /// now stand: her next outcome tells each.
    pub now_opened: Vec<Value>,
}

/// The one applier: her state with one turn's proposals applied, as deltas to `state` as it stands at commit, and what
/// was applied and refused. `key` names the turn (`<run>-t<turn>`); `now` is the commit's time. A failed turn applies
/// nothing. Closed entries older than `CLOSED_KEPT_DAYS` are removed first; a closed entry with no `closedAt` (an outside
/// put that closed it without one) is stamped `now` at the first commit that sees it, and removed `CLOSED_KEPT_DAYS` after
/// that (B7), so none is kept forever.
pub(crate) fn apply(state: &Value, record: &Value, prose: &str, key: &str, now: DateTime<Utc>) -> (Value, Applied) {
    // Her state as the commit found it: what she was shown is held against this, so a change this turn's own proposals
    // made is not an outside put.
    let started = state.clone();
    let mut state = state.clone();
    let mut applied = Applied::default();
    let kept_until = now - Duration::days(CLOSED_KEPT_DAYS);
    if let Some(entries) = state.get_mut("commitments").and_then(Value::as_array_mut) {
        let closed_at = |entry: &Value| entry["closedAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
        for entry in entries.iter_mut().filter(|entry| closed(entry["status"].as_str().unwrap_or_default()) && closed_at(entry).is_none()) {
            entry["closedAt"] = json!(now.to_rfc3339());
        }
        let before = entries.len();
        entries.retain(|entry| !closed(entry["status"].as_str().unwrap_or_default()) || entry["closedAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).is_none_or(|at| at.with_timezone(&Utc) > kept_until));
        applied.pruned = before - entries.len();
        // A receipt that no longer answers the entry's need is none (map 16.27): an outside put changed the target, or
        // its time is no time. It is cleared.
        for entry in entries.iter_mut().filter(|entry| RECEIPT.iter().any(|field| entry.get(*field).is_some()) && receipt(entry).is_none()) {
            clear_receipt(entry);
        }
    }
    // Released holds go as closed promises go; an open hold stays until the asker lets it go.
    if let Some(holds) = state.get_mut("holds").and_then(Value::as_array_mut) {
        let released_at = |hold: &Value| hold["releasedAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
        for hold in holds.iter_mut().filter(|hold| hold["status"] == "released" && released_at(hold).is_none()) {
            hold["releasedAt"] = json!(now.to_rfc3339());
        }
        let before = holds.len();
        holds.retain(|hold| hold["status"] != "released" || released_at(hold).is_none_or(|at| at.with_timezone(&Utc) > kept_until));
        applied.pruned += before - holds.len();
    }
    if record.get("failed").is_some() || record["interpreter"].get("failed").is_some() {
        return (state, applied);
    }
    let proposals: Vec<Value> = record["interpreter"]["state"].as_array().cloned().unwrap_or_default();
    for raw in proposals {
        let Ok(proposal) = serde_json::from_value::<Proposal>(raw.clone()) else {
            applied.refused.push(json!({ "proposal": raw, "reason": Refusal::NotAProposal }));
            continue;
        };
        if let Err(reason) = apply_one(&mut state, &started, &proposal, record, prose, key, now, &mut applied) {
            applied.refused.push(json!({ "proposal": raw, "reason": reason }));
        }
    }
    rehold(&mut state, &applied);
    carry_held(&mut state, record, &mut applied);
    block_on_failed_reads(&mut state, record, &mut applied);
    receive_reads(&mut state, record, key, now, &mut applied);
    (state, applied)
}

/// A hold this apply opened starts with what a hold it released had carried, when both are the same asker's over the same
/// place (K56): an asker who lets a hold go and asks again in one wake asks for the same thing, and the texts held under
/// the first are held under the second. The released hold keeps its own carries until it is pruned.
fn rehold(state: &mut Value, applied: &Applied) {
    for opened in &applied.held {
        let Some(released) = applied.unheld.iter().find(|released| released["from"] == opened["from"] && released["room"] == opened["room"]) else {
            continue;
        };
        let carried: Vec<Value> = released["carries"].as_array().cloned().unwrap_or_default();
        if let Some(hold) = state.get_mut("holds").and_then(Value::as_array_mut).into_iter().flatten().find(|hold| hold["id"] == opened["id"]) {
            hold["carries"] = json!(carried);
        }
    }
}

/// Each entry of the decision's `carry` (map 16.31.3, K51), written to its hold after the holds this apply opened: every
/// draft she did not send while the hold was open, and nothing else decides it. The hold's handle is a hold listed to the
/// Interpreter (`h1`), or the line an open hold opened from (`q3`). Each text is carried whole, a duplicate (the same
/// text under `span::fold`) is skipped, and a text past the room `CARRIES_BYTES` leaves the hold is carried clipped to
/// it, when the room holds a grapheme and the ellipsis, and the entry is reported in `carries_full`. A handle no open hold answers carries nothing, and is reported. The decision proposes and
/// the commit writes.
fn carry_held(state: &mut Value, record: &Value, applied: &mut Applied) {
    let decision = &record["interpreter"];
    for entry in decision["carry"].as_array().into_iter().flatten() {
        let (Some(text), Some(handle)) = (entry["text"].as_str(), entry["hold"].as_str()) else {
            applied.held_unrecorded.push(entry.clone());
            continue;
        };
        let listed = decision["holds"].as_array().into_iter().flatten().find(|listed| listed["id"].as_str() == Some(handle)).map(|listed| listed["entry"].clone());
        let line = decision["lines"].as_array().into_iter().flatten().find(|line| line["id"].as_str() == Some(handle)).map(|line| line["event"].clone());
        let hold = state.get_mut("holds").and_then(Value::as_array_mut).into_iter().flatten().find(|hold| {
            hold["status"] == "open" && (listed.as_ref().is_some_and(|entry| hold["id"] == *entry) || line.as_ref().is_some_and(|event| hold["event"] == *event))
        });
        let Some(hold) = hold else {
            applied.held_unrecorded.push(entry.clone());
            continue;
        };
        if !hold["carries"].is_array() {
            hold["carries"] = json!([]);
        }
        let carries = hold["carries"].as_array_mut().expect("carries is an array");
        if carries.iter().filter_map(Value::as_str).any(|carried| span::fold_text(carried) == span::fold_text(text)) {
            continue;
        }
        let used: usize = carries.iter().filter_map(Value::as_str).map(str::len).sum();
        if used + text.len() <= CARRIES_BYTES {
            carries.push(json!(text));
            continue;
        }
        let clipped = super::select::clip(text, CARRIES_BYTES.saturating_sub(used));
        if clipped.len() <= CARRIES_BYTES.saturating_sub(used) && clipped != "…" {
            carries.push(json!(clipped));
        }
        applied.carries_full.push(entry.clone());
    }
}

/// The fields of a receipt on an entry.
const RECEIPT: [&str; 3] = ["readAt", "readId", "readOf"];

fn clear_receipt(entry: &mut Value) {
    if let Some(fields) = entry.as_object_mut() {
        for field in RECEIPT {
            fields.remove(field);
        }
    }
}

/// When the entry's receipt says what it needs was read (map 16.26, 16.27): `readAt` a time in RFC 3339, and `readOf`,
/// the normal form of what was read, a read that answers the entry's need (`read::answers`), returned after her latest
/// reopen of it (`reopened_at`). Anything else is no receipt.
pub(crate) fn receipt(entry: &Value) -> Option<DateTime<Utc>> {
    let at = DateTime::parse_from_rfc3339(entry["readAt"].as_str()?).ok()?.with_timezone(&Utc);
    let fresh = reopened_at(entry).is_none_or(|reopened| at > reopened);
    (fresh && answers(&needed_read(entry)?, entry["readOf"].as_str()?)).then_some(at)
}

/// When her own words last reopened the entry (map 16.28.3, Self's ruling on K36 finding 1): a reopen says the read
/// behind the close was not enough, so a read that returned before it is spent for this entry. Only a read that returned
/// after it stands behind a keep: a receipt written after it, or a read of this wake. A conversation read carries no time,
/// so after a reopen none counts.
fn reopened_at(entry: &Value) -> Option<DateTime<Utc>> {
    entry["reopened"].as_array()?.iter().filter_map(|said| DateTime::parse_from_rfc3339(said["at"].as_str()?).ok()).map(|at| at.with_timezone(&Utc)).max()
}

/// The receipt of a read on the promise that needs it (map 16.26, 16.27): when a read that answers an open promise's
/// need returns, in any room and at any time, and her thought went on from it (`after_byte`: a continuation that failed
/// leaves none), the entry records when (`readAt`), which read (`readId`, `<turn>-r<n>`) and what it read (`readOf`). A
/// kept close later accepts it, so a read made in another room or after the conversation's window still stands behind
/// the keep. A search answers no need, so it writes no receipt.
fn receive_reads(state: &mut Value, record: &Value, key: &str, now: DateTime<Utc>, applied: &mut Applied) {
    let returned: Vec<&Value> = record["interpreter"]["reads"].as_array().into_iter().flatten().filter(|read| read["ok"] == true && read["after_byte"].is_u64()).collect();
    for entry in state.get_mut("commitments").and_then(Value::as_array_mut).into_iter().flatten().filter(|entry| entry["status"] == "open") {
        let Some(needed) = needed_read(entry) else { continue };
        let Some((read, of)) = returned.iter().find_map(|read| read_key(read).filter(|of| answers(&needed, of)).map(|of| (read, of))) else {
            continue;
        };
        entry["readAt"] = json!(now.to_rfc3339());
        entry["readId"] = json!(format!("{key}-r{}", read["n"]));
        entry["readOf"] = json!(of);
        applied.read.push(entry.clone());
    }
}

/// `promise_block` (map 16.24.3), a row of the applier with its evidence a read's receipt: an open promise that needs a
/// read becomes `blocked` when this turn read that target, of any kind, and found nothing. It cites the read. A read that
/// succeeded leaves the promise open: telling the person is the kept act.
fn block_on_failed_reads(state: &mut Value, record: &Value, applied: &mut Applied) {
    let failed: Vec<&Value> = record["interpreter"]["reads"].as_array().into_iter().flatten().filter(|read| read["ok"] == false && read["failure"] == "not_found").collect();
    for entry in state.get_mut("commitments").and_then(Value::as_array_mut).into_iter().flatten().filter(|entry| entry["status"] == "open") {
        let Some(key) = needed_read(entry) else { continue };
        // Only a read or search of the needed item itself blocks it (Soul's R7): a search of its repo for something else
        // does not.
        let Some(read) = failed.iter().find(|read| read_key(read).as_deref() == Some(key.as_str())) else {
            continue;
        };
        entry["status"] = json!("blocked");
        entry["blockedBy"] = json!({ "act": "read", "n": read["n"], "what": read["what"] });
        applied.blocked.push(entry.clone());
    }
}

/// The normal form of the read an entry needs, when it needs one.
fn needed_read(entry: &Value) -> Option<String> {
    match serde_json::from_value::<Needs>(entry["needs"].clone()).ok()? {
        Needs::Read { request } => Some(request.normal()),
        Needs::Words | Needs::Lacking => None,
    }
}

/// The read a reaffirmation's `needs` narrows the entry's need to, when it does (map 16.28.6, 16.29.4): the entry needs a
/// search, and `needs` is a read of one thing in the same repo, a file, a pull request or a commit: no search, and not the
/// repo itself, whose root read lists its pull requests and would answer the need without reading the thing. Invariant: a
/// search need narrows only to one thing in its repo, and only through a line of hers to the person that named it.
fn narrows(entry: &Value, needs: &Needs) -> Option<ReadRequest> {
    let Ok(Needs::Read { request: need }) = serde_json::from_value::<Needs>(entry["needs"].clone()) else { return None };
    let Needs::Read { request: named } = needs else { return None };
    let (ReadRequest::Repo(searched), ReadRequest::Repo(target)) = (&need, named) else { return None };
    let repo = repo_name(searched).filter(|repo| repo_name(target).as_deref() == Some(repo.as_str()))?;
    let one_thing = named.normal() != ReadRequest::Repo(format!("GameCult/{repo}")).normal();
    (need.search() && !named.search() && one_thing).then(|| named.clone())
}

/// The read of this conversation that found what `request` reads, by its normal form, as `readBefore` records it (K64):
/// when it was made, and what it read. None when no read of it found anything, or the record gives no time, and for a
/// search (K71, map 16.34.8): a search reads none of what it finds, so a search need stays a search need, narrowed only by
/// a reaffirmation naming one item (K40), whichever came first.
fn read_before(request: &ReadRequest, record: &Value) -> Option<Value> {
    if request.search() {
        return None;
    }
    let key = request.normal();
    let read = record["interpreter"]["conversation_reads"].as_array()?.iter().find(|read| read["found"] == true && read["key"].as_str() == Some(key.as_str()))?;
    let at = read["at"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok())?;
    Some(json!({ "at": at.with_timezone(&Utc).to_rfc3339(), "of": key }))
}

/// The normal form of what a read's receipt read.
fn read_key(read: &Value) -> Option<String> {
    serde_json::from_value::<ReadRequest>(read["request"].clone()).ok().map(|request| request.normal())
}

/// Whether a read that answers the need `key` (`read::answers`: the thing itself, never a search) stands behind a keep
/// citing `draft` (map 16.25.2, 16.26, 16.27): the entry's own receipt (`receipt`), one of the conversation's reads that
/// found it (`conversation_reads`, from her `already_read`, K26) unless she reopened the entry (`reopened_at`), or one of this wake's that came back before she typed
/// the draft: her thought after a read begins at its `after_byte`, and a draft typed before that was written without it.
fn read_behind(entry: &Value, key: &str, record: &Value, prose: &str, draft: &Evidence) -> bool {
    let decision = &record["interpreter"];
    let conversation = reopened_at(entry).is_none().then(|| decision["conversation_reads"].as_array()).flatten();
    if receipt(entry).is_some() || conversation.into_iter().flatten().any(|read| read["found"] == true && read["key"].as_str().is_some_and(|read| answers(key, read))) {
        return true;
    }
    let Evidence::Draft(n) = draft else { return false };
    let Some(typed_at) = drafts(prose).drafts.iter().find(|found| found.n == *n).map(|found| found.start) else {
        return false;
    };
    decision["reads"].as_array().into_iter().flatten().any(|read| read["ok"] == true && read_key(read).is_some_and(|read| answers(key, &read)) && read["after_byte"].as_u64().and_then(|at| usize::try_from(at).ok()).is_some_and(|at| at <= typed_at))
}

/// Whether the entry she was shown (`listed["held"]`) is the entry as the commit found it (`started`): an outside put
/// that changed it in any field wins this turn (4.4 rule 3, B6), and a change this turn's own proposals made does not
/// count against her. A listing without the copy fails closed.
fn held(listed: &Value, started: &Value) -> bool {
    started["commitments"].as_array().into_iter().flatten().find(|entry| entry["id"] == listed["entry"]).is_some_and(|found| listed["held"] == *found)
}

#[allow(clippy::too_many_arguments)]
fn apply_one(state: &mut Value, started: &Value, proposal: &Proposal, record: &Value, prose: &str, key: &str, now: DateTime<Utc>, applied: &mut Applied) -> Result<(), Refusal> {
    let evidence = match proposal {
        Proposal::PromiseOpen { evidence, .. } | Proposal::PromiseClose { evidence, .. } | Proposal::HoldOpen { evidence, .. } | Proposal::HoldRelease { evidence, .. } => evidence,
        Proposal::PromiseReopen { promise, words, needs, reached } => return reopen(state, started, record, prose, now, applied, Reopen { promise, words, needs: needs.as_ref(), reached: *reached }),
    };
    if !accepts(proposal, evidence) {
        return Err(Refusal::EvidenceNotAccepted);
    }
    let resolved = resolve(evidence, record, prose)?;
    match (proposal, resolved) {
        (Proposal::HoldOpen { words, place, .. }, Resolved::Heard { event, sender, room, at_ms, text, .. }) => hold_open(state, key, applied, words, *place, Ask { event, sender, room, at_ms, text }),
        (Proposal::HoldRelease { hold, .. }, resolved) => hold_release(state, started, record, now, applied, hold, resolved),
        (_, resolved) => apply_promise(state, started, proposal, resolved, record, prose, key, now, applied),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_promise(state: &mut Value, started: &Value, proposal: &Proposal, resolved: Resolved, record: &Value, prose: &str, key: &str, now: DateTime<Utc>, applied: &mut Applied) -> Result<(), Refusal> {
    if !state["commitments"].is_array() {
        state["commitments"] = json!([]);
    }
    match (proposal, resolved) {
        (Proposal::PromiseOpen { words: promised, to, reaffirms, needs, reached, now: stated_now, .. }, Resolved::Sent { event, room, text: posted, .. }) => {
            // Distinct promises to one person each open their own entry (Soul's R7); a promise said again is one only by
            // `reaffirms`.
            if let Some(id) = reaffirms {
                let listed = record["interpreter"]["promises"].as_array().into_iter().flatten().find(|shown| shown["id"].as_str() == Some(id.trim())).ok_or(Refusal::NoSuchPromise)?;
                let entries = state["commitments"].as_array_mut().expect("commitments is an array");
                let entry = entries.iter_mut().find(|entry| entry["id"] == listed["entry"]).ok_or(Refusal::OutsidePutRemovedTarget)?;
                if closed(entry["status"].as_str().unwrap_or_default()) || closed(listed["status"].as_str().unwrap_or_default()) {
                    return Err(Refusal::AlreadyClosed);
                }
                if !held(listed, started) {
                    return Err(Refusal::OutsidePutChanged);
                }
                if entry["to"] != json!(to) {
                    return Err(Refusal::ReaffirmsAnother);
                }
                // Said again: the words, verbatim, when and where; the three newest kept.
                let mut again = entry["reaffirmed"].as_array().cloned().unwrap_or_default();
                again.push(json!({ "at": now.to_rfc3339(), "event": event, "words": words_of(&posted, promised) }));
                let keep = again.len().saturating_sub(REAFFIRMED_KEPT);
                entry["reaffirmed"] = json!(again[keep..]);
                // A line of hers that went out to the person and names one thing in the repo a search need searches
                // narrows the need to it, and its receipt goes with the old target (map 16.28.6). Any other `needs` on a
                // reaffirmation is ignored: a `words` one never drops a read need.
                if let Some(narrower) = needs.as_ref().and_then(|needs| narrows(entry, needs)) {
                    clear_receipt(entry);
                    // A read of this conversation already read the one thing (K64): what she has keeps it.
                    match read_before(&narrower, record) {
                        Some(before) => {
                            entry["needs"] = json!(Needs::Words);
                            entry["readBefore"] = before;
                        }
                        None => entry["needs"] = json!(Needs::Read { request: narrower }),
                    }
                }
                applied.reaffirmed.push(entry.clone());
                return Ok(());
            }
            let entries = state["commitments"].as_array_mut().expect("commitments is an array");
            // One line can carry several promises (B3): the same words to the same person from the same line open once.
            if entries.iter().any(|entry| entry["event"] == event.as_str() && entry["to"] == json!(to) && entry["words"].as_str().is_some_and(|held| held == words_of(&posted, promised)) && !closed(entry["status"].as_str().unwrap_or_default())) {
                return Err(Refusal::AlreadyOpen);
            }
            let words = words_of(&posted, promised);
            // A read need whose target a read of this conversation already found is kept by what she has (K64): the body
            // refuses that read again (K26), so the need is her words, and the read it rests on is recorded.
            let before = match needs {
                Some(Needs::Read { request }) => read_before(request, record),
                _ => None,
            };
            let needs = if before.is_some() { Some(Needs::Words) } else { needs.clone() };
            // Whether it opens is derived (map 16.25.2): words open; a read opens when code found its target within reach;
            // something lacking, or a need not named, is blocked.
            let open = opens(needs.as_ref(), *reached);
            let mut entry = json!({
                "id": format!("c-{key}-{}", applied.opened.len() + 1), "to": to, "room": room, "event": event, "madeAt": now.to_rfc3339(),
                "words": words, "status": if open { "open" } else { "blocked" }, "closedAt": null, "closedBy": null, "extensions": {}
            });
            if let Some(needs) = needs {
                entry["needs"] = json!(needs);
            }
            if let Some(before) = before {
                entry["readBefore"] = before;
            }
            entries.push(entry.clone());
            // Told once, as what nothing in her turn did, when it opens: a blocked one is told by her line's gap.
            if *stated_now && open {
                applied.now_opened.push(entry.clone());
            }
            applied.opened.push(entry);
            Ok(())
        }
        (Proposal::PromiseClose { promise, how, thought, still_stands, evidence }, resolved) => {
            let listed = record["interpreter"]["promises"].as_array().into_iter().flatten().find(|shown| shown["id"].as_str() == Some(promise.trim())).ok_or(Refusal::NoSuchPromise)?;
            let entries = state["commitments"].as_array_mut().expect("commitments is an array");
            let entry = entries.iter_mut().find(|entry| entry["id"] == listed["entry"]).ok_or(Refusal::OutsidePutRemovedTarget)?;
            let status = entry["status"].as_str().unwrap_or_default().to_owned();
            // Closed already: as she was shown it, or this turn. A reopened entry is not closed again in the turn it reopened.
            if closed(&status) || closed(listed["status"].as_str().unwrap_or_default()) {
                return Err(Refusal::AlreadyClosed);
            }
            // The whole entry against the turn's starting copy: an outside put wins on any field it changed (B6).
            if !held(listed, started) {
                return Err(Refusal::OutsidePutChanged);
            }
            // Every close rests on her own thought this turn (Soul's R9, map 16.25.2): a passage of her prose, and one that
            // does not hold the promise as still owed. Patience is not a release, and a line that went out is not a keep
            // while her prose says she still owes it.
            let cited = thought.as_ref().is_some_and(|thought| resolve(&Evidence::Prose(thought.clone()), record, prose).is_ok());
            if !cited {
                return Err(Refusal::CloseUnquoted);
            }
            if *still_stands {
                return Err(Refusal::CloseContradicted);
            }
            // A keep rests on what keeping it needs (map 16.25.2, 16.26): not a blocked entry; a typed `needs`, since a
            // `needs` that does not parse as `Needs`, or none at all, says nothing of what a keep requires; and for a
            // read, a read of its target behind the line.
            if *how == How::Kept {
                if status == "blocked" {
                    return Err(Refusal::BlockedNotKeepable);
                }
                match serde_json::from_value::<Needs>(entry["needs"].clone()) {
                    Err(_) => return Err(Refusal::NeedsMalformed),
                    Ok(Needs::Read { request }) if !read_behind(entry, &request.normal(), record, prose, evidence) => return Err(Refusal::NeedsUnread),
                    Ok(_) => {}
                }
            }
            let (act, event, words, who, by_id) = match (how, resolved) {
                (How::Kept | How::Withdrawn, Resolved::Sent { act, event, text, room, mentions }) => {
                    if !reaches(entry, &room, &mentions, record) {
                        return Err(Refusal::NotWherePromised);
                    }
                    (act, json!(event), json!(text), Value::Null, Value::Null)
                }
                (How::Released, Resolved::Heard { event, sender, room, at_ms, who, .. }) => {
                    let by_promisee = match entry["to"].as_str() {
                        Some(to) => sender == to,
                        None => entry["room"].as_str() == Some(room.as_str()),
                    };
                    if !by_promisee {
                        return Err(Refusal::ReleaseNotByPromisee);
                    }
                    let made = entry["madeAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| millis(at.with_timezone(&Utc)));
                    if made.is_none_or(|made| at_ms <= made) {
                        return Err(Refusal::ReleaseBeforePromise);
                    }
                    // The person's words are not copied into her state: the event points to them.
                    ("released", json!(event), Value::Null, json!(who), json!(sender))
                }
                _ => return Err(Refusal::EvidenceNotAccepted),
            };
            entry["status"] = json!(match how {
                How::Kept => "kept",
                How::Withdrawn => "withdrawn",
                How::Released => "released",
            });
            entry["closedAt"] = json!(now.to_rfc3339());
            entry["closedBy"] = json!({ "act": act, "event": event, "words": words });
            applied.closed.push(json!({ "entry": entry.clone(), "how": how, "to_name": listed["to_name"], "by": who, "by_id": by_id }));
            Ok(())
        }
        (Proposal::PromiseOpen { .. } | Proposal::HoldOpen { .. } | Proposal::HoldRelease { .. }, _) => Err(Refusal::EvidenceNotAccepted),
        (Proposal::PromiseReopen { .. }, _) => unreachable!("a reopen returns before its evidence is resolved"),
    }
}

/// Who may open a hold (Q-J, map 16.28.9): anyone she heard, Minds included, as recommended (a). The one place a
/// different ruling changes: humans only would test `sender` against the operators here.
fn may_hold(_sender: &str) -> bool {
    true
}

/// The asker's line a hold opens from.
struct Ask {
    event: String,
    sender: String,
    room: String,
    at_ms: u64,
    text: String,
}

fn rfc3339_of(at_ms: u64) -> Value {
    i64::try_from(at_ms).ok().and_then(DateTime::<Utc>::from_timestamp_millis).map_or(Value::Null, |at| json!(at.to_rfc3339()))
}

/// `hold_open` (map 16.28.5): the asker's line, the words of it that name what is held and where, located in it, and
/// where it covers, the room derived by code. One hold per line. Her agreement is not asked: the ask binds. An ask code
/// can attribute to a listed line holds whether or not its words could be quoted (map 16.30.4, K47): words that are not at
/// least `PROSE_MIN_WORDS` words standing in the asker's line (`span::locate`) open it with `words: null`, the asker's line
/// its evidence.
fn hold_open(state: &mut Value, key: &str, applied: &mut Applied, words: &str, place: Where, asked: Ask) -> Result<(), Refusal> {
    if !may_hold(&asked.sender) {
        return Err(Refusal::EvidenceNotAccepted);
    }
    let quote = words.trim();
    let located = (super::narrate::words(quote) >= PROSE_MIN_WORDS).then(|| span::locate(&asked.text, quote)).flatten();
    if !state["holds"].is_array() {
        state["holds"] = json!([]);
    }
    let holds = state["holds"].as_array_mut().expect("holds is an array");
    if holds.iter().any(|hold| hold["event"] == asked.event.as_str()) {
        return Err(Refusal::AlreadyHeld);
    }
    let hold = json!({
        "id": format!("h-{key}-{}", applied.held.len() + 1), "from": asked.sender, "room": match place { Where::Here => json!(asked.room), Where::Anywhere => Value::Null },
        "event": asked.event, "madeAt": rfc3339_of(asked.at_ms), "words": located.map(|span| &asked.text[span.start..span.end]), "status": "open", "releasedAt": null, "releasedBy": null
    });
    holds.push(hold.clone());
    applied.held.push(hold);
    Ok(())
}

/// `hold_release` (map 16.28.5, 16.29.3): an open hold listed to the Interpreter, let go by a line from its asker after the
/// ask, and by nothing else.
fn hold_release(state: &mut Value, started: &Value, record: &Value, now: DateTime<Utc>, applied: &mut Applied, id: &str, resolved: Resolved) -> Result<(), Refusal> {
    let listed = record["interpreter"]["holds"].as_array().into_iter().flatten().find(|shown| shown["id"].as_str() == Some(id.trim())).ok_or(Refusal::NoSuchHold)?;
    let hold = state["holds"].as_array_mut().into_iter().flatten().find(|hold| hold["id"] == listed["entry"]).ok_or(Refusal::OutsidePutRemovedTarget)?;
    if hold["status"] != "open" {
        return Err(Refusal::NoSuchHold);
    }
    if !started["holds"].as_array().into_iter().flatten().any(|found| found["id"] == listed["entry"] && listed["held"] == *found) {
        return Err(Refusal::OutsidePutChanged);
    }
    let Resolved::Heard { event, sender, at_ms, .. } = resolved else { return Err(Refusal::EvidenceNotAccepted) };
    if hold["from"].as_str() != Some(sender.as_str()) {
        return Err(Refusal::ReleaseNotByAsker);
    }
    let made = hold["madeAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| millis(at.with_timezone(&Utc)));
    if made.is_none_or(|made| at_ms <= made) {
        return Err(Refusal::ReleaseBeforeHold);
    }
    let by = json!({ "act": "heard", "event": event });
    hold["status"] = json!("released");
    hold["releasedAt"] = json!(now.to_rfc3339());
    hold["releasedBy"] = by;
    applied.unheld.push(hold.clone());
    Ok(())
}

/// Whether a promise needing `needs` is open rather than blocked (map 16.25.2): words open; a read opens when code found
/// its target within reach; something lacking, or a need not named, is blocked. One derivation, at open and at reopen.
pub(crate) fn opens(needs: Option<&Needs>, reached: bool) -> bool {
    match needs {
        Some(Needs::Words) => true,
        Some(Needs::Read { .. }) => reached,
        Some(Needs::Lacking) | None => false,
    }
}

/// A reopen as the applier takes it.
struct Reopen<'a> {
    promise: &'a str,
    words: &'a str,
    needs: Option<&'a Needs>,
    reached: bool,
}

/// `promise_reopen` (map 16.28.3): her own words this turn say a close she can see was wrong. Code checks only what it can
/// see: the words stand in her prose, the entry is listed to her as closed, her own line closed it (`closedBy.act` `said`
/// or `amended`, map 16.29.4), and not this turn. The
/// entry goes back to open or blocked by `opens`, its close and its receipt are cleared, so the read that kept it falsely
/// keeps it no more, and `reopened` records her words. Whether the words say "not done" is the Interpreter's reading.
fn reopen(state: &mut Value, started: &Value, record: &Value, prose: &str, now: DateTime<Utc>, applied: &mut Applied, proposed: Reopen) -> Result<(), Refusal> {
    let listed = record["interpreter"]["promises"].as_array().into_iter().flatten().find(|shown| shown["id"].as_str() == Some(proposed.promise.trim())).ok_or(Refusal::NoSuchPromise)?;
    let entries = state["commitments"].as_array_mut().ok_or(Refusal::OutsidePutRemovedTarget)?;
    let entry = entries.iter_mut().find(|entry| entry["id"] == listed["entry"]).ok_or(Refusal::OutsidePutRemovedTarget)?;
    if applied.closed.iter().any(|done| done["entry"]["id"] == entry["id"]) {
        return Err(Refusal::ClosedThisTurn);
    }
    if !held(listed, started) {
        return Err(Refusal::OutsidePutChanged);
    }
    if !closed(entry["status"].as_str().unwrap_or_default()) {
        return Err(Refusal::AlreadyOpen);
    }
    if !matches!(entry["closedBy"]["act"].as_str(), Some("said" | "amended")) {
        return Err(Refusal::NotHerClose);
    }
    let quote = proposed.words.trim();
    let located = (words(quote) >= PROSE_MIN_WORDS).then(|| span::locate(prose, quote)).flatten().ok_or(Refusal::ReopenUnquoted)?;
    let said = &prose[located.start..located.end];
    if let Some(needs) = proposed.needs {
        entry["needs"] = json!(needs);
    }
    let needs = serde_json::from_value::<Needs>(entry["needs"].clone()).ok();
    entry["status"] = json!(if opens(needs.as_ref(), proposed.reached) { "open" } else { "blocked" });
    entry["closedAt"] = Value::Null;
    entry["closedBy"] = Value::Null;
    clear_receipt(entry);
    let mut again = entry["reopened"].as_array().cloned().unwrap_or_default();
    again.push(json!({ "at": now.to_rfc3339(), "words": said }));
    let keep = again.len().saturating_sub(REAFFIRMED_KEPT);
    entry["reopened"] = json!(again[keep..]);
    applied.reopened.push(entry.clone());
    Ok(())
}

#[cfg(test)]
mod tests;
