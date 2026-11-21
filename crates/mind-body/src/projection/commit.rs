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
//! Built rows: `promise_open` and `promise_close` (K22). C3b adds rows to `accepts` and arms to `apply_one`; there is no
//! second path. Inner-state kinds will accept her own prose only: how an event lands is her appraisal, so `Heard` is
//! accepted only for a fact about what someone else did (a release).
//!
//! Open promises (`commitments`, map 16.22.1) open only from a line that went out, close only on an act of hers that
//! succeeded or on a release by the person she promised, and are removed `CLOSED_KEPT_DAYS` after they close; their
//! history stays in the trace. An entry holds no narrative slot: `words` is what she posted, verbatim.

use chrono::{DateTime, Duration, Utc};
use ghostlight_persona_projection::SourceSpan;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::interpret::drafts;
use super::narrate::words;
use super::read::ReadRequest;

/// How long a closed promise stays in her state before the commit removes it.
pub(crate) const CLOSED_KEPT_DAYS: i64 = 7;
/// How many reaffirmations an entry keeps: the newest.
const REAFFIRMED_KEPT: usize = 3;
/// The fewest words a passage of her prose cited as evidence may be (section 4.1's `source_quote`).
const PROSE_MIN_WORDS: usize = 4;

/// What a proposal rests on (map 16.22.7): a passage of her thought, one of her drafts this wake, a line she heard, by
/// its id in the Interpreter's list, or a read performed this wake (16.22.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Evidence {
    Prose(String),
    Draft(usize),
    Heard(String),
    Read(usize),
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

/// One state change the Interpreter proposes. `promise` names an open promise by its id in the Interpreter's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Proposal {
    /// `reaffirms` names an open promise of hers, by its id in the Interpreter's list, that these words promise again to
    /// the same person (map 16.24.2): no entry opens, and the entry gains the words as said again.
    PromiseOpen {
        words: String,
        to: Option<String>,
        doable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reaffirms: Option<String>,
        /// What she must read to keep it (map 16.24.3): a read target.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        needs: Option<String>,
        evidence: Evidence,
    },
    /// A release also cites `thought`, a passage of her prose this turn that takes the release up, and says whether that
    /// prose holds the promise as still standing (`still_stands`, Soul's R9): a release her own prose contradicts is
    /// refused.
    PromiseClose {
        promise: String,
        how: How,
        evidence: Evidence,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        still_stands: bool,
    },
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
    /// No read was performed this wake.
    NoSuchRead,
    /// The promise id is none the Interpreter listed.
    NoSuchPromise,
    /// The entry is gone from her state: an outside put removed it (4.4 rule 4).
    OutsidePutRemovedTarget,
    /// The entry changed outside her turn after she was shown it, in any field: the outside put wins this turn (4.4 rule
    /// 3, B6).
    OutsidePutChanged,
    /// Closed already, this turn.
    AlreadyClosed,
    /// The same promise to the same person from the same line is open already.
    AlreadyOpen,
    /// A blocked promise is not hers to keep: nothing she has can do it.
    BlockedNotKeepable,
    /// A release cited to a line from someone other than the person she promised.
    ReleaseNotByPromisee,
    /// A release cited to a line said before she made the promise.
    ReleaseBeforePromise,
    /// A release that cites no passage of her prose this turn (Soul's R9).
    ReleaseUnquoted,
    /// A release her own prose contradicts: it says the promise still stands (Soul's R9).
    ReleaseContradicted,
    /// A reaffirmation naming a promise to someone else.
    ReaffirmsAnother,
    /// A reaffirmation naming a promise that is no longer open or blocked.
    ReaffirmsClosed,
    /// A keep or a withdrawal said where the person she promised was not: not the promise's room, nor a direct message
    /// with them (B5).
    NotWherePromised,
}

/// Which evidence each kind accepts: the table of map 16.22.7, one row per kind (and per close).
///
/// | proposal | evidence | needs | bound |
/// |---|---|---|---|
/// | `promise_open` | `Draft` | the line went out | one promise per person per draft; `reaffirms` an open one of the same person's opens none |
/// | `promise_close` kept | `Draft`, `Read` | the act succeeded | not a blocked entry; a line in the promise's room or a direct message with the person |
/// | `promise_close` withdrawn | `Draft` | the line went out | a blocked entry too: a line telling the person she cannot do it; in the promise's room or a direct message with the person |
/// | `promise_close` released | `Heard` | — | from the person promised, after the promise |
fn accepts(proposal: &Proposal, evidence: &Evidence) -> bool {
    matches!(
        (proposal, evidence),
        (Proposal::PromiseOpen { .. }, Evidence::Draft(_))
            | (Proposal::PromiseClose { how: How::Kept, .. }, Evidence::Draft(_) | Evidence::Read(_))
            | (Proposal::PromiseClose { how: How::Withdrawn, .. }, Evidence::Draft(_))
            | (Proposal::PromiseClose { how: How::Released, .. }, Evidence::Heard(_))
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
    /// A read she performed this wake that returned: what it was, in code's words.
    Read { what: String },
    /// A line she heard: its event, sender, room and time.
    Heard { event: String, sender: String, room: String, at_ms: u64, who: String },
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
            let located = (words(quote) >= PROSE_MIN_WORDS).then(|| found.thought(prose).into_iter().find_map(|(start, end)| SourceSpan::locate(&prose[start..end], quote))).flatten();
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
            .map(|line| Resolved::Heard { event: text(&line["event"]), sender: text(&line["sender"]), room: text(&line["room"]), at_ms: line["at_ms"].as_u64().unwrap_or_default(), who: text(&line["who"]) })
            .ok_or(Refusal::NoSuchLine),
        // A read resolves only when it returned (map 16.22.3): one that failed did nothing.
        Evidence::Read(k) => decision["reads"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|read| read["n"].as_u64() == Some(*k as u64) && read["ok"] == true)
            .map(|read| Resolved::Read { what: text(&read["what"]) })
            .ok_or(Refusal::NoSuchRead),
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
}

/// The one applier: her state with one turn's proposals applied, as deltas to `state` as it stands at commit, and what
/// was applied and refused. `key` names the turn (`<run>-t<turn>`); `now` is the commit's time. A failed turn applies
/// nothing. Closed entries older than `CLOSED_KEPT_DAYS` are removed first; a closed entry with no `closedAt` (an outside
/// put that closed it without one) is stamped `now` at the first commit that sees it, and removed `CLOSED_KEPT_DAYS` after
/// that (B7), so none is kept forever.
pub(crate) fn apply(state: &Value, record: &Value, prose: &str, key: &str, now: DateTime<Utc>) -> (Value, Applied) {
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
        if let Err(reason) = apply_one(&mut state, &proposal, record, prose, key, now, &mut applied) {
            applied.refused.push(json!({ "proposal": raw, "reason": reason }));
        }
    }
    block_on_failed_reads(&mut state, record, &mut applied);
    (state, applied)
}

/// `promise_block` (map 16.24.3), a row of the applier with its evidence a read's receipt: an open promise that needs a
/// read becomes `blocked` when this turn read that target, or searched the same repo, and found nothing. It cites the
/// read. A read that succeeded leaves the promise open: telling the person is the kept act.
fn block_on_failed_reads(state: &mut Value, record: &Value, applied: &mut Applied) {
    let failed: Vec<&Value> = record["interpreter"]["reads"].as_array().into_iter().flatten().filter(|read| read["ok"] == false && read["failure"] == "not_found").collect();
    for entry in state.get_mut("commitments").and_then(Value::as_array_mut).into_iter().flatten().filter(|entry| entry["status"] == "open") {
        let Some(needs) = entry["needs"].as_str().map(str::to_owned) else { continue };
        // Only a read or search of the needed item itself blocks it (Soul's R7): a search of its repo for something else
        // does not.
        let key = ReadRequest::Repo(needs.clone()).normal();
        let Some(read) = failed.iter().find(|read| read["request"]["target"].as_str().is_some_and(|target| ReadRequest::Repo(target.to_owned()).normal() == key)) else {
            continue;
        };
        entry["status"] = json!("blocked");
        entry["blockedBy"] = json!({ "act": "read", "n": read["n"], "what": read["what"] });
        applied.blocked.push(entry.clone());
    }
}

fn apply_one(state: &mut Value, proposal: &Proposal, record: &Value, prose: &str, key: &str, now: DateTime<Utc>, applied: &mut Applied) -> Result<(), Refusal> {
    let evidence = match proposal {
        Proposal::PromiseOpen { evidence, .. } | Proposal::PromiseClose { evidence, .. } => evidence,
    };
    if !accepts(proposal, evidence) {
        return Err(Refusal::EvidenceNotAccepted);
    }
    let resolved = resolve(evidence, record, prose)?;
    if !state["commitments"].is_array() {
        state["commitments"] = json!([]);
    }
    match (proposal, resolved) {
        (Proposal::PromiseOpen { words: promised, to, doable, reaffirms, needs, .. }, Resolved::Sent { event, room, text: posted, .. }) => {
            // Distinct promises to one person each open their own entry (Soul's R7); a promise said again is one only by
            // `reaffirms`.
            if let Some(id) = reaffirms {
                let listed = record["interpreter"]["promises"].as_array().into_iter().flatten().find(|shown| shown["id"].as_str() == Some(id.trim())).ok_or(Refusal::NoSuchPromise)?;
                let entries = state["commitments"].as_array_mut().expect("commitments is an array");
                let entry = entries.iter_mut().find(|entry| entry["id"] == listed["entry"]).ok_or(Refusal::OutsidePutRemovedTarget)?;
                if !matches!(entry["status"].as_str(), Some("open" | "blocked")) {
                    return Err(Refusal::ReaffirmsClosed);
                }
                if listed["held"] != *entry {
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
                applied.reaffirmed.push(entry.clone());
                return Ok(());
            }
            let entries = state["commitments"].as_array_mut().expect("commitments is an array");
            // One line can carry several promises (B3): the same words to the same person from the same line open once.
            if entries.iter().any(|entry| entry["event"] == event.as_str() && entry["to"] == json!(to) && entry["words"].as_str().is_some_and(|held| held == words_of(&posted, promised)) && !closed(entry["status"].as_str().unwrap_or_default())) {
                return Err(Refusal::AlreadyOpen);
            }
            let words = words_of(&posted, promised);
            let entry = json!({
                "id": format!("c-{key}-{}", applied.opened.len() + 1), "to": to, "room": room, "event": event, "madeAt": now.to_rfc3339(),
                "words": words, "status": if *doable { "open" } else { "blocked" }, "closedAt": null, "closedBy": null, "extensions": {}
            });
            let mut entry = entry;
            if let Some(needs) = needs {
                entry["needs"] = json!(needs);
            }
            entries.push(entry.clone());
            applied.opened.push(entry);
            Ok(())
        }
        (Proposal::PromiseClose { promise, how, thought, still_stands, .. }, resolved) => {
            let listed = record["interpreter"]["promises"].as_array().into_iter().flatten().find(|shown| shown["id"].as_str() == Some(promise.trim())).ok_or(Refusal::NoSuchPromise)?;
            let entries = state["commitments"].as_array_mut().expect("commitments is an array");
            let entry = entries.iter_mut().find(|entry| entry["id"] == listed["entry"]).ok_or(Refusal::OutsidePutRemovedTarget)?;
            let status = entry["status"].as_str().unwrap_or_default().to_owned();
            if closed(&status) && applied.closed.iter().any(|done| done["entry"]["id"] == entry["id"]) {
                return Err(Refusal::AlreadyClosed);
            }
            // The whole entry against the turn's starting copy: an outside put wins on any field it changed (B6). A listing
            // without the copy fails closed.
            if listed["held"] != *entry {
                return Err(Refusal::OutsidePutChanged);
            }
            let (act, event, words, who) = match (how, resolved) {
                (How::Kept, _) if status == "blocked" => return Err(Refusal::BlockedNotKeepable),
                (How::Kept | How::Withdrawn, Resolved::Sent { act, event, text, room, mentions }) => {
                    if !reaches(entry, &room, &mentions, record) {
                        return Err(Refusal::NotWherePromised);
                    }
                    (act, json!(event), json!(text), Value::Null)
                }
                // A read that kept a promise closes it (map 16.22.3): it reached no room, so no room bound applies.
                (How::Kept, Resolved::Read { what }) => ("read", Value::Null, json!(what), Value::Null),
                (How::Released, Resolved::Heard { event, sender, room, at_ms, who }) => {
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
                    // Her own prose this turn is the evidence it is a release (Soul's R9): a passage of it, and one that
                    // does not hold the promise as still standing. Patience is not a release.
                    let cited = thought.as_ref().is_some_and(|thought| resolve(&Evidence::Prose(thought.clone()), record, prose).is_ok());
                    if !cited {
                        return Err(Refusal::ReleaseUnquoted);
                    }
                    if *still_stands {
                        return Err(Refusal::ReleaseContradicted);
                    }
                    // The person's words are not copied into her state: the event points to them.
                    ("released", json!(event), Value::Null, json!(who))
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
            applied.closed.push(json!({ "entry": entry.clone(), "how": how, "to_name": listed["to_name"], "by": who }));
            Ok(())
        }
        (Proposal::PromiseOpen { .. }, _) => Err(Refusal::EvidenceNotAccepted),
    }
}

#[cfg(test)]
mod tests;
