//! One turn (map 16.36.2, items 2 and 6): the packet, the decision, the actuation, the commit and the record. The
//! simulator's room and the live mouth are the two actuators; `take` is the one turn they share, so the simulator tests
//! the turn the Minds take on chat. Her records are her trace: what she last did, what she showed lately, what she has
//! said in this conversation and when she last woke are read back from them (`history`), and kept nowhere else.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::commit;
use super::{Organs, Request, project};
use crate::chat_client::{Chat, ChatSendRequest, SendBasis, TailLine};

/// How many of her earlier projections freshness remembers, and how many of her records a packet reads.
const RECENT: usize = 5;
const RECORDS: usize = 50;

/// How an actuator answered a send: the event it made, or why it made none (the refusal's name).
pub(crate) enum Sent {
    Posted(String),
    Refused(String),
}

/// The refusal that kept an amendment out of the room, or none when it was made.
pub(crate) type Edited = Option<&'static str>;

/// What a turn's decision reaches the world through. A refusal is an answer the record keeps, never a fault.
pub(crate) trait Actuator {
    /// Say `text` in `room`, replying to the line `in_reply_to` and waking `mentions`, where the actuator carries them. `id`
    /// names this send, `{key}:s{index}` of the turn's key and the line's place in what she decided: the one source of the
    /// mouth's transaction id, so the same turn sent again is the same send and no two sends of a turn share one.
    fn send(&self, id: &str, room: &str, text: &str, in_reply_to: Option<&str>, mentions: &[String]) -> Sent;
    /// Add `added` to her line `event`.
    fn edit(&self, event: &str, added: &str) -> Edited;
}

/// The mouth as the actuator. `chat_send_request.v2` carries no mentions and no reply link, so her line goes out plain and
/// the receipt records the text that went, not the decision; the mouth has no edit, so an amendment is refused
/// `no_edit_at_the_mouth` and told to her as not amended. Each send is its own transaction, the id `take` names.
pub(crate) struct Mouth<'a> {
    pub chat: &'a dyn Chat,
    pub persona: String,
    /// The newest event of each room her input held, by the room's alias; a room her input did not hold has none.
    pub seen: BTreeMap<String, String>,
    /// When her process began.
    pub since_unix_ms: u64,
    /// Her own lines the room tail holds that follow a line she answers now: what an earlier start of this same turn already posted
    /// (its record did not land). A send whose words are among them is that send, and posts nothing again.
    pub posted: Vec<TailLine>,
    /// The `posted` lines a send has already counted, so two sends of the same words are two lines.
    pub counted: RefCell<BTreeSet<String>>,
}

/// The first words of a line, the same head the mouth keeps of a message in a later context.
fn head(text: &str) -> String {
    text.trim().chars().take(200).collect()
}

/// The transaction id a send goes out under: the turn's id and a digest of the words, so a retry of the same words is the same
/// transaction (the homeserver answers it with the event it made, for as long as it remembers), and other words are another one
/// and never get the old event back.
pub(crate) fn wire_id(id: &str, text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    format!("{id}.{}", digest.iter().take(4).map(|byte| format!("{byte:02x}")).collect::<String>())
}

impl Actuator for Mouth<'_> {
    fn send(&self, id: &str, room: &str, text: &str, _in_reply_to: Option<&str>, _mentions: &[String]) -> Sent {
        // The homeserver forgets a transaction after 30 to 60 minutes (Synapse `HttpTransactionCache`), so a retry later than
        // that would post again. Her line already in the room is the receipt: it is that send.
        let earlier = self.posted.iter().find(|line| line.room == room && head(&line.body) == head(text) && !self.counted.borrow().contains(&line.event_id));
        if let Some(line) = earlier {
            self.counted.borrow_mut().insert(line.event_id.clone());
            return Sent::Posted(line.event_id.clone());
        }
        let basis = SendBasis { seen_event_id: self.seen.get(room).cloned(), since_unix_ms: self.since_unix_ms };
        let request = ChatSendRequest { request_id: wire_id(id, text), persona: self.persona.clone(), room_alias: room.to_owned(), text: text.to_owned(), basis: Some(basis) };
        match self.chat.send(&request) {
            Ok(receipt) => match (receipt.event_id, receipt.refusal) {
                (_, Some(refusal)) => Sent::Refused(refusal.name().to_owned()),
                (Some(event), None) => Sent::Posted(event),
                (None, None) => Sent::Refused("no_event".to_owned()),
            },
            Err(_) => Sent::Refused("unreachable".to_owned()),
        }
    }

    fn edit(&self, _event: &str, _added: &str) -> Edited {
        Some("no_edit_at_the_mouth")
    }
}

/// One turn taken: what `project` reported, her record of it (the commit's work under `committed`) and her state after it.
pub(crate) struct Taken {
    pub report: Value,
    pub record: Value,
    pub state: Value,
}

/// One turn: `project` through the Interpreter, each said line through `actuator.send`, each amendment through
/// `actuator.edit`, the record of what happened, and the commit's application of her proposals to her state. `key` names
/// the turn (`<run>-t<turn>`). A failed turn sends nothing, amends nothing and applies nothing.
pub(crate) fn take(organs: &Organs, request: &Request, actuator: &dyn Actuator, key: &str, now: DateTime<Utc>) -> Taken {
    let report = project(organs, request, now).unwrap_or_else(|fault| json!({ "error": format!("{fault:#}") }));
    let render = &report["renders"][0];
    // Which stage's failure ended the turn, and whether the connector's typed kind made it an outage. A `project` error is no stage's:
    // it is the setup that is wrong (her tuning, her own id), and is no outage either.
    let stage = [render, &render["persona"], &render["interpreter"]].into_iter().find(|part| part.get("failed").is_some());
    let failed = report.get("error").or_else(|| stage.map(|part| &part["failed"])).map(|fault| fault.as_str().unwrap_or_default().to_owned());
    let outage = report.get("error").is_none() && stage.is_some_and(|part| part["outage"] == true);
    let here = request.room.clone().unwrap_or_default();
    let mut record = match &failed {
        Some(failed) if outage => json!({ "failed": failed, "outage": true }),
        Some(failed) => json!({ "failed": failed }),
        None => {
            // What she says is the Interpreter's decision alone.
            let (mut posted, mut refused_sends, mut edited) = (Vec::new(), Vec::new(), Vec::new());
            for (index, decided) in render["interpreter"]["said"].as_array().into_iter().flatten().enumerate() {
                let room = decided["room"].as_str().unwrap_or(&here);
                let text = decided["text"].as_str().unwrap_or_default();
                let mentions: Vec<String> = decided["mentions"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                let reply = decided["in_reply_to"]["event"].as_str();
                match actuator.send(&format!("{key}:s{index}"), room, text, reply, &mentions) {
                    Sent::Posted(event) => posted.push(json!({ "event": event, "room": room, "text": text })),
                    Sent::Refused(refusal) => refused_sends.push(match reply {
                        Some(event) => json!({ "room": room, "text": text, "in_reply_to": event, "refusal": refusal }),
                        None => json!({ "room": room, "text": text, "refusal": refusal }),
                    }),
                }
            }
            for amended in render["interpreter"]["amended"].as_array().into_iter().flatten() {
                let event = amended["event"].as_str().unwrap_or_default();
                edited.push(json!({ "event": event, "refusal": actuator.edit(event, amended["added"].as_str().unwrap_or_default()) }));
            }
            json!({ "interpreter": render["interpreter"], "posted": posted, "edited": edited, "refused_sends": refused_sends })
        }
    };
    // A later step of her wake that broke (a continuation or a later Interpreter call, map 16.22.3): what was decided
    // before it went out, and she is told the rest broke off.
    if let Some(step) = ["continuation_failed", "later_failed"].into_iter().find(|step| render["interpreter"].get(*step).is_some()) {
        record["broke_after"] = json!(step);
    }
    let (state, applied) = commit::apply(request.state.as_ref().unwrap_or(&Value::Null), &record, key, now);
    record["committed"] = json!(applied);
    if render["selected"].is_array() {
        record["selected"] = render["selected"].clone();
    }
    record["at"] = json!(now.to_rfc3339());
    Taken { report, record, state }
}

/// What her records say of her: her last turn's record, the ids her last projections selected, her last records and
/// when she last woke. The one reader, over a run's list or her trace.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Past {
    pub last_outcome: Option<Value>,
    pub recent: Vec<Vec<String>>,
    pub records: Vec<Value>,
    pub last_wake: Option<DateTime<Utc>>,
}

/// Her `records`, oldest first, read.
pub(crate) fn history(records: &[Value]) -> Past {
    let selected = |record: &Value| record["selected"].as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>());
    let mut recent: Vec<Vec<String>> = records.iter().filter_map(selected).collect();
    recent.drain(..recent.len().saturating_sub(RECENT));
    Past {
        last_outcome: records.last().cloned(),
        recent,
        records: records[records.len().saturating_sub(RECORDS)..].to_vec(),
        last_wake: last_wake(records),
    }
}

/// When she last woke: the last record that is no failure. A wake is a turn whose record carries a decision.
pub(crate) fn last_wake(records: &[Value]) -> Option<DateTime<Utc>> {
    records.iter().rev().find(|record| record.get("failed").is_none()).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests;
