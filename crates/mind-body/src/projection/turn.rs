//! One turn (map 16.36.2, items 2 and 6): the packet, the decision, the actuation, the commit and the record. The
//! simulator's room and the live mouth are the two actuators; `take` is the one turn they share, so the simulator tests
//! the turn the Minds take on chat. Her records are her trace: what she last did, what she showed lately, what she has
//! said in this conversation and when she last woke are read back from them (`history`), and kept nowhere else.
//!
//! A turn is two steps, `decide` and `deliver`, so the live drain can make its record durable between them: the record of a
//! decision carries every line it owes, words and send id (`owed`), and `deliver` settles them. A line is decided, for
//! whoever asks (`decided`), when her trace holds a record of it with nothing owed.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::commit;
use super::{Organs, Request, project};
use crate::chat_client::{Chat, ChatSendRequest, Reading, SendBasis};

/// How many of her earlier projections freshness remembers, and how many of her records a packet reads.
const RECENT: usize = 5;
const RECORDS: usize = 50;

/// How an actuator answered a send: the event it made, why it made none (the refusal's name), that no answer came, so the
/// send is still owed, or that it made no attempt at all.
pub(crate) enum Sent {
    Posted(String),
    Refused(String),
    Lost,
    /// The mouth attempted nothing: the send is certainly not posted, still owed, and goes out as a first send later.
    Unattempted,
    /// The mouth cannot say whether an earlier try posted: the send is never repeated, and is recorded unknown.
    Unknown,
}

/// Which pass over a record's owed sends this is. `Within` makes the sends (a first send or a repeat, as each send's mark says); `Past` is a start that finds the
/// record older than the homeserver remembers an id.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pass {
    Within,
    Past,
}

/// The refusal that kept an amendment out of the room, or none when it was made.
pub(crate) type Edited = Option<&'static str>;

/// What a turn's decision reaches the world through. A refusal is an answer the record keeps, never a fault.
pub(crate) trait Actuator {
    /// Say `text` in `room`, replying to the line `in_reply_to` and waking `mentions`, where the actuator carries them. `id`
    /// names this send, `{key}:s{index}` of the turn's key and the line's place in what she decided, and the record keeps it:
    /// the mouth's transaction id is this id, so a send repeated from the record is the same transaction.
    fn send(&self, id: &str, room: &str, text: &str, in_reply_to: Option<&str>, mentions: &[String], resend: bool) -> Sent;
    /// Add `added` to her line `event`.
    fn edit(&self, event: &str, added: &str) -> Edited;
}

/// The mouth as the actuator. `chat_send_request.v2` carries no mentions and no reply link, so her line goes out plain and
/// the receipt records the text that went, not the decision; the mouth has no edit, so an amendment is refused
/// `no_edit_at_the_mouth` and told to her as not amended. Each send is its own transaction, the id the record names.
pub(crate) struct Mouth<'a> {
    pub chat: &'a dyn Chat,
    pub persona: String,
    /// The newest event of each room her input held, by the room's alias; a room her input did not hold has none.
    pub seen: BTreeMap<String, String>,
    /// When her process began.
    pub since_unix_ms: u64,
}

impl Actuator for Mouth<'_> {
    fn send(&self, id: &str, room: &str, text: &str, _in_reply_to: Option<&str>, _mentions: &[String], resend: bool) -> Sent {
        let basis = SendBasis { seen_event_id: self.seen.get(room).cloned(), since_unix_ms: self.since_unix_ms };
        let request = ChatSendRequest { request_id: id.to_owned(), persona: self.persona.clone(), room_alias: room.to_owned(), text: text.to_owned(), basis: Some(basis), resend };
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

/// One turn: `decide`, then `deliver`. `seq` is the record's place in her trace: the length it had when the record was appended.
pub(crate) fn take(organs: &Organs, request: &Request, actuator: &dyn Actuator, key: &str, now: DateTime<Utc>, seq: u64) -> Taken {
    let mut taken = decide(organs, request, key, now);
    taken.record["seq"] = json!(seq);
    deliver(actuator, &mut taken.record, Pass::Within, seq + 1, &mut BTreeSet::new(), &mut |_| true);
    taken
}

/// The Interpreter's decision, with nothing sent: `project` through the Interpreter, the record of what she decided (each said
/// line as an owed send under its id `{key}:s{index}`, each amendment as one to make) and the commit's application of her
/// proposals to her state. `key` names the turn. A failed turn decided nothing and owes nothing.
pub(crate) fn decide(organs: &Organs, request: &Request, key: &str, now: DateTime<Utc>) -> Taken {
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
            let owed: Vec<Value> = render["interpreter"]["said"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, decided)| {
                    let mentions: Vec<&str> = decided["mentions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let mut send = json!({ "id": format!("{key}:s{index}"), "room": decided["room"].as_str().unwrap_or(&here), "text": decided["text"].as_str().unwrap_or_default(), "mentions": mentions });
                    if let Some(event) = decided["in_reply_to"]["event"].as_str() {
                        send["in_reply_to"] = json!(event);
                    }
                    send
                })
                .collect();
            let amend: Vec<Value> = render["interpreter"]["amended"].as_array().into_iter().flatten().map(|amended| json!({ "event": amended["event"].as_str().unwrap_or_default(), "added": amended["added"].as_str().unwrap_or_default() })).collect();
            json!({ "interpreter": render["interpreter"], "posted": [], "edited": [], "refused_sends": [], "owed": owed, "amend": amend })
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

/// The send is not handed over: the mark is removed.
fn unmark(send: &mut Value) {
    if let Some(fields) = send.as_object_mut() {
        fields.remove("handed");
    }
}

/// Settles what `record` owes through `actuator`: each owed send is posted, refused (a refusal is an answer) or, when no answer
/// came, still owed. The only receipt is the mouth's answer to a send, an event id; her lines in the room's tail are never one. The
/// amendments follow once nothing is owed. A record that owes nothing is the shape the simulator and the mouth share.
///
/// Each send's `handed` mark says it was handed to the mouth. It is written ahead (`ahead` makes the record durable, and the send is not made when
/// it cannot) so a record read later says exactly which sends the mouth may have attempted. A send not handed over goes out as a first send, with
/// its basis; one handed over is repeated under its recorded id and says so (`resend`), so the homeserver answers it with the original event, and a
/// refusal of such a repeat leaves the earlier try's outcome unknown. A mouth that attempted no PUT (`NotSent`) clears the mark this call made.
/// `Pass::Past` (the record is older than the homeserver remembers an id) makes no send: each send handed over is recorded in `unknown_sends`, neither
/// posted nor refused, and she is told it may or may not have gone out; each not handed over is refused as not sent, which is all that is known. `stalled`
/// holds the rooms whose earlier send got no answer, was not sent or went unknown in this start: nothing is sent into them after it, so her lines never
/// arrive out of order and none goes in before she is told, and a send held back stays owed. Each send this call settles unknown or refused is
/// stamped `seq`, once, the length her trace had when it was settled: the stamp is what says whether she has been told (`untold`), and a record rewritten later keeps it.
pub(crate) fn deliver(actuator: &dyn Actuator, record: &mut Value, pass: Pass, seq: u64, stalled: &mut BTreeSet<String>, ahead: &mut dyn FnMut(&Value) -> bool) {
    let owed: Vec<Value> = record["owed"].as_array().cloned().unwrap_or_default();
    let mut still = Vec::new();
    for (index, mut send) in owed.iter().cloned().enumerate() {
        let (room, text) = (send["room"].as_str().unwrap_or_default().to_owned(), send["text"].as_str().unwrap_or_default().to_owned());
        let reply = send["in_reply_to"].as_str().map(str::to_owned);
        let refusal = |why: &str| match reply.as_deref() {
            Some(event) => json!({ "room": room, "text": text, "in_reply_to": event, "refusal": why, "seq": seq }),
            None => json!({ "room": room, "text": text, "refusal": why, "seq": seq }),
        };
        let mentions: Vec<String> = send["mentions"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        let unknown_send = |record: &mut Value, stalled: &mut BTreeSet<String>| {
            let unknown = json!({ "room": room, "text": text, "seq": seq });
            match record["unknown_sends"].as_array_mut() {
                Some(unknowns) => unknowns.push(unknown),
                None => record["unknown_sends"] = json!([unknown]),
            }
            stalled.insert(room.clone());
        };
        let handed = send["handed"] == true;
        if pass == Pass::Past {
            if handed {
                unknown_send(record, stalled);
            } else if let Some(refused) = record["refused_sends"].as_array_mut() {
                refused.push(refusal("not_sent_past_the_window"));
            }
            continue;
        }
        if stalled.contains(&room) {
            still.push(send);
            continue;
        }
        if !handed {
            // Write ahead of the attempt: what is owed now is what is still owed, this send marked, and what follows it.
            send["handed"] = json!(true);
            record["owed"] = json!(still.iter().chain(std::iter::once(&send)).chain(&owed[index + 1..]).collect::<Vec<_>>());
            if !ahead(record) {
                unmark(&mut send);
                stalled.insert(room.clone());
                still.push(send);
                continue;
            }
        }
        match actuator.send(send["id"].as_str().unwrap_or_default(), &room, &text, reply.as_deref(), &mentions, handed) {
            Sent::Posted(event) => record["posted"].as_array_mut().into_iter().for_each(|posted| posted.push(json!({ "event": event, "room": room, "text": text }))),
            Sent::Refused(why) => record["refused_sends"].as_array_mut().into_iter().for_each(|refused| refused.push(refusal(&why))),
            Sent::Lost => {
                stalled.insert(room.clone());
                still.push(send);
            }
            Sent::Unattempted => {
                stalled.insert(room.clone());
                if !handed {
                    unmark(&mut send);
                }
                still.push(send);
            }
            Sent::Unknown => unknown_send(record, stalled),
        }
    }
    if still.is_empty() {
        let amend: Vec<Value> = record["amend"].as_array().cloned().unwrap_or_default();
        if let Some(fields) = record.as_object_mut() {
            fields.remove("owed");
            fields.remove("amend");
        }
        for amended in amend {
            let event = amended["event"].as_str().unwrap_or_default();
            let edit = json!({ "event": event, "refusal": actuator.edit(event, amended["added"].as_str().unwrap_or_default()) });
            if let Some(edited) = record["edited"].as_array_mut() {
                edited.push(edit);
            }
        }
    } else {
        record["owed"] = json!(still);
    }
}

/// The events her trace shows she has decided: every line a record that did not fail held (`held`, the room's event ids the drain
/// read for it), whether its sends went out or are still owed, and every line set aside (`set_aside`). A decision is made once, when
/// it is written; a send owed from it is delivered as recorded and the line is never decided again. The one reader of "was this
/// line decided", for the drain and the poll alike.
pub(crate) fn decided(records: &[Value]) -> BTreeSet<&str> {
    let mut done = BTreeSet::new();
    for record in records.iter().filter(|record| record.get("failed").is_none()) {
        done.extend(record["held"].as_array().into_iter().flatten().filter_map(Value::as_str));
        done.extend(record["set_aside"].as_array().into_iter().flatten().filter_map(|aside| aside["event"].as_str()));
    }
    done
}

/// The events held by a decision that still owes a send: the ack never passes one.
pub(crate) fn owing(records: &[Value]) -> BTreeSet<&str> {
    let mut owing = BTreeSet::new();
    for record in records.iter().filter(|record| owes_send(record)) {
        owing.extend(record["held"].as_array().into_iter().flatten().filter_map(Value::as_str));
    }
    owing
}

/// How many records at the end of her trace are failures in a row, and when the last of them was made: what the poll backs off by.
pub(crate) fn failed_run(records: &[Value]) -> (u32, Option<DateTime<Utc>>) {
    let run = records.iter().rev().take_while(|record| record.get("failed").is_some()).count();
    let at = records.last().filter(|_| run > 0).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc));
    (u32::try_from(run).unwrap_or(u32::MAX), at)
}

/// What her records say of her: her last turn's record, the ids her last projections selected, her last records and
/// when she last woke. The one reader, over a run's list or her trace. A failed turn is in her trace and not in her packet's
/// window: an outage that fails every wake for an hour must not push her real turns out of it, so only her last outcome may be
/// one.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Past {
    pub last_outcome: Option<Value>,
    pub recent: Vec<Vec<String>>,
    pub records: Vec<Value>,
    pub last_wake: Option<DateTime<Utc>>,
}

/// Whether `record` owes a send: a record that did not fail and still holds a send in `owed`. The one place that says so, for the drain, the
/// ack and the poll alike.
pub(crate) fn owes_send(record: &Value) -> bool {
    record.get("failed").is_none() && record["owed"].as_array().is_some_and(|owed| !owed.is_empty())
}

/// Whether any record of hers still owes a send.
pub(crate) fn owes(records: &[Value]) -> bool {
    records.iter().any(owes_send)
}

/// A real turn: a record that decided something. A failed turn decided nothing, and a record that only set lines aside is no turn. The one
/// definition, for what she is told of her last turn (`history`) and for what her trace holds untold (`untold`).
pub(crate) fn is_real(record: &Value) -> bool {
    record.get("failed").is_none() && record.get("set_aside").is_none()
}

/// What her trace holds that she has not been told, from whichever record holds it: each send unknown (`unknown_sends`) or refused
/// (`refused_sends`), each line set aside, each put refused and a failed turn (once, whatever the number), as `{kind, ..}` rows. The one derivation
/// of it. An item is told at her next real turn, once. Time is no part of it: a record's place in her trace is `seq`, the length the trace had
/// when it was appended, and a send settled unknown or refused carries `seq` too, the length when it was settled. An item is untold while no real
/// turn has `seq` at or after its stamp (a turn appended after the item was made); a set-aside line, a failed turn and a put refused have the stamp
/// one past their record's own place. A rewrite keeps `seq`, so where a record sits decides nothing, and a clock that steps back changes nothing.
fn untold(records: &[Value]) -> Vec<Value> {
    let last_start = records.iter().filter(|record| is_real(record)).filter_map(|record| record["seq"].as_u64()).max();
    let fresh = |stamp: Option<u64>| stamp.is_some_and(|made| last_start.is_none_or(|start| start < made));
    let after = |record: &Value| record["seq"].as_u64().map(|place| place + 1);
    let mut told = Vec::new();
    let mut failed = false;
    for record in records {
        if record.get("failed").is_some() {
            failed |= fresh(after(record));
            continue;
        }
        for (kind, field) in [("unknown", "unknown_sends"), ("refused", "refused_sends")] {
            told.extend(record[field].as_array().into_iter().flatten().filter(|sent| fresh(sent["seq"].as_u64())).map(|sent| json!({ "kind": kind, "room": sent["room"], "text": sent["text"] })));
        }
        if fresh(after(record)) {
            told.extend(record["set_aside"].as_array().into_iter().flatten().map(|line| json!({ "kind": "set_aside", "room": line["room"], "sender": line["sender"], "text": line["text"] })));
            if record.get("put_refused").is_some() {
                told.push(json!({ "kind": "not_kept" }));
            }
        }
    }
    if failed {
        told.push(json!({ "kind": "failed" }));
    }
    told
}

/// The rooms of the sends her trace shows unknown and not yet told (`untold`): no newer line goes into them until a real turn of hers has told her.
pub(crate) fn untold_rooms(records: &[Value]) -> BTreeSet<String> {
    untold(records).iter().filter(|item| item["kind"] == "unknown").filter_map(|item| item["room"].as_str().map(str::to_owned)).collect()
}

/// Her `records`, oldest first, read.
pub(crate) fn history(records: &[Value]) -> Past {
    let selected = |record: &Value| record["selected"].as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>());
    let real: Vec<&Value> = records.iter().filter(|record| record.get("failed").is_none()).collect();
    let mut recent: Vec<Vec<String>> = real.iter().copied().filter_map(selected).collect();
    recent.drain(..recent.len().saturating_sub(RECENT));
    Past {
        last_outcome: {
            // What she is told of her last turn is her last real turn's record, whatever lies after it, with what her trace holds untold. When she
            // has had no real turn, what is untold is told alone.
            let untold = untold(records);
            match records.iter().rev().find(|record| is_real(record)).cloned() {
                Some(mut last) => {
                    if !untold.is_empty() {
                        last["untold"] = json!(untold);
                    }
                    Some(last)
                }
                None => (!untold.is_empty()).then(|| json!({ "untold": untold })),
            }
        },
        recent,
        records: real[real.len().saturating_sub(RECORDS)..].iter().map(|record| (*record).clone()).collect(),
        last_wake: last_wake(records),
    }
}

/// When she last woke: the last record that is no failure. A wake is a turn whose record carries a decision.
pub(crate) fn last_wake(records: &[Value]) -> Option<DateTime<Utc>> {
    records.iter().rev().find(|record| record.get("failed").is_none()).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests;
