//! `say` (map 16.38.4, 16.38.5): one line through the mouth, written ahead in her trace and settled in place.
//!
//! What survives of the drain's sends lives here and nowhere else:
//! - **Write-ahead.** Her trace takes a `say` row with status `handed` before the mouth is called. A trace that refuses the row
//!   sends nothing, and the model reads `not_sent`.
//! - **Send ids.** `{wake}:c{n}`, the wake's key and the say's place in it: the mouth's transaction id, so a repeat is the same send.
//! - **Resend.** A row still `handed` at the next start (no answer came) is sent again under its id with `resend` inside
//!   `OWED_WINDOW_S`, and settled `unknown` past it (`settle_handed`). The mouth vouches for a resend only for an id it attempted.
//! - **Room order.** A say into a room that holds a `handed` row, or an `unknown` one she has not been told of, is refused
//!   `room_unsettled`: her lines never arrive out of order, and none goes in before she knows what became of the last.
//!
//! The row is the one record of what became of a send. The receipt the model reads, and the receipt row a settlement writes
//! at the next start, are what she is told; the row is what the mouth is asked again from.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use model_connector::ToolDefinition;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Executor, Ledger, Receipt, Status, TraceLedger, arguments};
use crate::chat_client::{Chat, ChatSendRequest, Reading, SendBasis};
use crate::persona::Trace;
use crate::projection::narrate::ToolCall;

/// How long a send id is safe to repeat: the homeserver's transaction memory, held short.
pub(crate) const OWED_WINDOW_S: i64 = 1800;

/// How the mouth answered a send: the event it made, why it made none (the refusal's name), that no answer came, so the
/// send stays handed, that it attempted nothing this time, or that whether an earlier try posted cannot be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Posted(String),
    Refused(String),
    Lost,
    Unattempted,
    Unknown,
}

/// The mouth, as her sends go through it: one path for her lines and the identity posts. `chat_send_request.v3` carries no
/// mentions and no reply link, so a line goes out plain.
pub(crate) struct Mouth<'a> {
    pub chat: &'a dyn Chat,
    pub persona: String,
    /// The newest event of each room her input has shown, by the room's alias; a room her input did not show has none. It grows as lines
    /// are shown (`shown`): a say is sent against it, and the mouth refuses one when another sender reached the room after it.
    pub seen: RefCell<BTreeMap<String, String>>,
    /// When her process began.
    pub since_unix_ms: u64,
}

impl Mouth<'_> {
    /// Her input has shown `event`, the newest of `room`: a say there is sent against it from now on. The one writer of `seen`.
    pub(crate) fn shown(&self, room: &str, event: &str) {
        self.seen.borrow_mut().insert(room.to_owned(), event.to_owned());
    }

    /// A line of hers: sent against what she had seen of the room.
    pub(crate) fn send(&self, id: &str, room: &str, text: &str, resend: bool) -> Sent {
        let basis = SendBasis { seen_event_id: self.seen.borrow().get(room).cloned(), since_unix_ms: self.since_unix_ms };
        self.post(id, room, text, Some(basis), resend)
    }

    /// The one send: the request, and its answer read by `Refusal::reading`.
    pub(crate) fn post(&self, id: &str, room: &str, text: &str, basis: Option<SendBasis>, resend: bool) -> Sent {
        let request = ChatSendRequest { request_id: id.to_owned(), persona: self.persona.clone(), room_alias: room.to_owned(), text: text.to_owned(), basis, resend, pose: None };
        match self.chat.send(&request) {
            Ok(receipt) => match (receipt.event_id, receipt.refusal) {
                (_, Some(refusal)) => match refusal.reading(resend) {
                    Reading::NoAnswer => Sent::Lost,
                    Reading::NotSent => Sent::Unattempted,
                    Reading::Unknown => Sent::Unknown,
                    Reading::Declined => Sent::Refused(refusal.name().to_owned()),
                },
                (Some(event), None) => Sent::Posted(event),
                (None, None) if resend => Sent::Unknown,
                (None, None) => Sent::Refused("no_event".to_owned()),
            },
            Err(_) => Sent::Lost,
        }
    }
}

/// Whether `room` holds a send she may not follow yet: a row still `handed`, or one settled `unknown` at or after `began`
/// (the place her trace had when this wake's packet was read), which she has not been told of. One settled unknown before it
/// was in this wake's packet.
pub(crate) fn unsettled(records: &[Value], room: &str, began: u64) -> bool {
    records.iter().filter(|row| row["agent"] == "say" && row["room"] == room).any(|row| match row["status"].as_str() {
        Some("handed") => true,
        Some("unknown") => row["settled"].as_u64().is_some_and(|settled| settled >= began),
        _ => false,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    room: String,
    text: String,
    #[serde(default)]
    #[allow(dead_code, reason = "the mouth carries no reply link yet; the agent may name one")]
    reply_to: Option<String>,
}

/// The `say` executor for one wake.
pub struct Say<'a> {
    pub(crate) mouth: &'a Mouth<'a>,
    pub(crate) trace: &'a dyn Trace,
    /// The wake's key: send ids and row keys derive from it.
    pub(crate) wake: &'a str,
    /// The place her trace had when this wake's packet was read.
    pub(crate) began: u64,
    pub(crate) clock: &'a dyn Fn() -> DateTime<Utc>,
    pub(crate) said: Cell<usize>,
}

impl Say<'_> {
    fn write(&self, key: &str, row: &Value) -> bool {
        match self.trace.record(key, row) {
            Ok(()) => true,
            Err(fault) => {
                eprintln!("mind-persona: the say row {key} was not rewritten: {fault:#}");
                false
            }
        }
    }
}

impl Executor for Say<'_> {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "say".into(),
            description: "Say one line aloud in a chat room, as her. `room` is the room's alias or id as the lines that woke her name it; `text` is the line. Answered with a receipt saying whether it went out.".into(),
            parameters_json: json!({ "type": "object", "properties": { "room": { "type": "string" }, "text": { "type": "string" }, "reply_to": { "type": "string", "description": "the event id of the line this answers" } }, "required": ["room", "text"], "additionalProperties": false }).to_string(),
        }]
    }

    fn run(&self, call: &ToolCall) -> Receipt {
        let args: Args = match arguments(call) {
            Ok(args) => args,
            Err(receipt) => return receipt,
        };
        let (room, text) = (args.room.trim().to_owned(), args.text);
        let fields = |more: Value| {
            let mut fields = json!({ "room": room, "text": text });
            fields.as_object_mut().expect("an object").extend(more.as_object().cloned().unwrap_or_default());
            fields
        };
        let records = match self.trace.records() {
            Ok(records) => records,
            Err(_) => return Receipt::new("say", Status::NotSent, fields(json!({ "why": "her trace could not be read, so nothing was sent" }))),
        };
        if unsettled(&records, &room, self.began) {
            return Receipt::new("say", Status::Refused, fields(json!({ "refusal": "room_unsettled", "why": "an earlier line of hers in this room has no known outcome yet" })));
        }
        let n = self.said.get() + 1;
        self.said.set(n);
        let (id, key) = (format!("{}:c{n}", self.wake), format!("{}-s{n}", self.wake));
        let mut row = json!({ "agent": "say", "key": key, "id": id, "wake": self.wake, "room": room, "text": text, "status": "handed", "seq": records.len(), "at": (self.clock)().to_rfc3339() });
        // Write-ahead: no send is made that her trace has not first recorded as handed.
        if self.trace.record(&key, &row).is_err() {
            return Receipt::new("say", Status::NotSent, fields(json!({ "why": "her trace refused the line's record, so nothing was sent" })));
        }
        let settled = |row: &mut Value| -> u64 {
            let place = self.trace.records().map_or(u64::MAX, |records| records.len() as u64);
            row["settled"] = json!(place);
            place
        };
        match self.mouth.send(&id, &room, &text, false) {
            Sent::Posted(event) => {
                row["status"] = json!("ok");
                row["event"] = json!(event);
                self.write(&key, &row);
                Receipt::new("say", Status::Ok, fields(json!({ "event": event })))
            }
            Sent::Refused(why) => {
                row["status"] = json!("refused");
                row["refusal"] = json!(why);
                self.write(&key, &row);
                Receipt::new("say", Status::Refused, fields(json!({ "refusal": why })))
            }
            Sent::Unattempted => {
                row["status"] = json!("not_sent");
                self.write(&key, &row);
                Receipt::new("say", Status::NotSent, fields(json!({ "why": "the mouth attempted nothing" })))
            }
            Sent::Unknown => {
                row["status"] = json!("unknown");
                settled(&mut row);
                self.write(&key, &row);
                Receipt::new("say", Status::Unknown, fields(json!({ "why": "whether it went out cannot be told" })))
            }
            // No answer: the row stays handed, and the next start asks the mouth again under the same id.
            Sent::Lost => Receipt::new("say", Status::Unknown, fields(json!({ "why": "the mouth gave no answer; it is asked again under the same id at her next wake" }))),
        }
    }
}

/// Step 2 of a start (map 16.38.2): every `say` row still `handed` is sent again under its id with `resend`, inside
/// `OWED_WINDOW_S`, and settled `unknown` past it. No model is called. Each row settled here is rewritten in place, and a
/// receipt row of the settlement is written for her next packet; a resend with no answer, or one the mouth did not attempt,
/// stays handed. `stem` keys the receipt rows.
pub(crate) fn settle_handed(trace: &dyn Trace, mouth: &Mouth<'_>, stem: &str, now: DateTime<Utc>) {
    let records = match trace.records() {
        Ok(records) => records,
        Err(fault) => return eprintln!("mind-persona: her trace was not read, so no handed line was settled: {fault:#}"),
    };
    let ledger = TraceLedger::new(trace, stem);
    for row in records.iter().filter(|row| row["agent"] == "say" && row["status"] == "handed") {
        let (key, id, room, text) = (row["key"].as_str().unwrap_or_default(), row["id"].as_str().unwrap_or_default(), row["room"].as_str().unwrap_or_default(), row["text"].as_str().unwrap_or_default());
        let age = row["at"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map_or(i64::MAX, |at| (now - at.with_timezone(&Utc)).num_seconds());
        let sent = if age <= OWED_WINDOW_S { mouth.send(id, room, text, true) } else { Sent::Unknown };
        let (status, event) = match sent {
            Sent::Posted(event) => (Status::Ok, Some(event)),
            Sent::Unknown | Sent::Refused(_) => (Status::Unknown, None),
            Sent::Lost | Sent::Unattempted => continue,
        };
        let mut settled = row.clone();
        settled["status"] = json!(if status == Status::Ok { "ok" } else { "unknown" });
        settled["settled"] = json!(records.len());
        if let Some(event) = &event {
            settled["event"] = json!(event);
        }
        if let Err(fault) = trace.record(key, &settled) {
            eprintln!("mind-persona: the say row {key} was not settled: {fault:#}");
            continue;
        }
        let receipt = Receipt::new("say", status, json!({ "room": room, "text": text, "event": event, "resent": true }));
        if let Err(fault) = ledger.append(json!({ "agent": "receipt", "at": now.to_rfc3339(), "wake": stem, "receipt": receipt.json() })) {
            eprintln!("mind-persona: the settlement of {key} was not recorded: {fault:#}");
        }
    }
}

#[cfg(test)]
mod tests;
