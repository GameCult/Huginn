//! The commit's applier (map 16.35.3, section 4.4): the one path by which a turn changes her state. The Interpreter
//! never writes state; its decision carries typed proposals (`Proposal`) under `state`, and the commit applies each as a
//! delta to her state as it stands at commit, or refuses it with a typed reason (`Refusal`) the report keeps. Self and
//! Life put from outside (`persona-only-state-writers-self-and-life`).
//!
//! A turn writes `thoughtMemory.shortTerm` and nothing else (ruling `persona-memory-not-machinery`, map 16.35.4):
//! - `remember` appends one anchored thought, a third-person note in her words of it, tagged with the turn's room, the
//!   people it concerns and `private` when it is; a note made in a direct message carries that room's `room:!…` tag, so
//!   `select::concerns` reads it as private by the existing convention;
//! - `resolve` sets one of her short-term memories, as the Interpreter's list mapped it, `resolved`;
//! - a short-term memory resolved more than `RESOLVED_KEPT_DAYS` ago is removed; one resolved with no time (an outside put)
//!   is stamped at the first commit that sees it.
//!
//! What she says she will do, what someone asked of her, and whom she owes an answer are no state of their own: they live
//! only as memories she chose to keep. A failed turn applies nothing.
//!
//! The simulator applies each turn's record to each Mind's in-run state copy; live, C3c's commit applies the same record
//! before its put.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How long a resolved short-term memory is kept before the commit removes it.
pub(crate) const RESOLVED_KEPT_DAYS: i64 = 7;

/// One state change the Interpreter proposes, named by its kind on the wire (`interpret::decide_in` builds them).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Proposal {
    /// A note she would want to still know (map 16.35.4): its words, the Matrix ids of the people it concerns, how much it
    /// matters to her (0..1), whether it is private, and the turn's room, when it had one.
    Remember { text: String, about: Vec<String>, importance: f64, private: bool, room: Option<String> },
    /// One of her memories this moment settles: its id in the Interpreter's list, and the state entry it is.
    Resolve { memory: String, entry: String },
}

/// Why the commit applied nothing of a proposal: what the report says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    /// Not a proposal the contract names.
    NotAProposal,
    /// The memory it settles is gone from her state: an outside put removed it after she was shown it (4.4 rule 4).
    OutsidePutRemovedTarget,
    /// The memory it settles is not a short-term one, and a turn writes nothing else.
    NotShortTerm,
}

/// What the commit did with one turn's proposals: the memories it wrote and settled, as they now stand, the proposals it
/// refused, with why, and how many resolved memories it removed.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct Applied {
    pub remembered: Vec<Value>,
    pub resolved: Vec<Value>,
    pub refused: Vec<Value>,
    pub pruned: usize,
}

/// The one applier: her state with one turn's proposals applied, and what was done. `key` names the turn
/// (`<run>-t<turn>`), and each memory it writes is `{key}-m{i}`; `now` is the commit's time. A failed turn applies nothing.
pub(crate) fn apply(state: &Value, record: &Value, key: &str, now: DateTime<Utc>) -> (Value, Applied) {
    let mut applied = Applied::default();
    if record.get("failed").is_some() || record["interpreter"].get("failed").is_some() {
        return (state.clone(), applied);
    }
    let mut state = state.clone();
    let stamp = json!(now.to_rfc3339());
    let kept_until = now - Duration::days(RESOLVED_KEPT_DAYS);
    let resolved_at = |entry: &Value| entry["updatedAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc));
    if state["thoughtMemory"]["shortTerm"].is_array() {
        let entries = short_term(&mut state);
        for entry in entries.iter_mut().filter(|entry| entry["status"] == "resolved" && resolved_at(entry).is_none()) {
            entry["updatedAt"] = stamp.clone();
        }
        let before = entries.len();
        entries.retain(|entry| entry["status"] != "resolved" || resolved_at(entry).is_none_or(|at| at > kept_until));
        applied.pruned = before - entries.len();
    }
    for raw in record["interpreter"]["state"].as_array().into_iter().flatten() {
        let Ok(proposal) = serde_json::from_value::<Proposal>(raw.clone()) else {
            applied.refused.push(json!({ "proposal": raw, "reason": Refusal::NotAProposal }));
            continue;
        };
        match proposal {
            Proposal::Remember { text, about, importance, private, room } => {
                let target = match (about.first(), &room) {
                    (Some(person), _) => json!({ "kind": "person", "id": person }),
                    (None, Some(room)) => json!({ "kind": "room", "id": room }),
                    (None, None) => json!({ "kind": "self", "id": state["personaId"] }),
                };
                let tags: Vec<String> = room.iter().map(|room| format!("room:{room}")).chain(about.iter().map(|id| format!("about:{id}"))).chain(private.then(|| "private".to_owned())).collect();
                let entry = json!({
                    "id": format!("{key}-m{}", applied.remembered.len() + 1),
                    "status": "active",
                    "target": target,
                    "summary": text,
                    "tension": "",
                    "actionImplication": "",
                    "intensity": importance.clamp(0.0, 1.0),
                    "createdAt": stamp,
                    "updatedAt": stamp,
                    "tags": tags,
                });
                short_term(&mut state).push(entry.clone());
                applied.remembered.push(entry);
            }
            Proposal::Resolve { entry, .. } => {
                let crystallized = state["thoughtMemory"]["memories"].as_array().is_some_and(|memories| memories.iter().any(|memory| memory["id"] == entry.as_str()));
                match short_term(&mut state).iter_mut().find(|memory| memory["id"] == entry.as_str()) {
                    Some(memory) => {
                        memory["status"] = json!("resolved");
                        memory["updatedAt"] = stamp.clone();
                        applied.resolved.push(memory.clone());
                    }
                    None => applied.refused.push(json!({ "proposal": raw, "reason": if crystallized { Refusal::NotShortTerm } else { Refusal::OutsidePutRemovedTarget } })),
                }
            }
        }
    }
    (state, applied)
}

/// Her short-term memories, as the one list a turn writes: made when her state has none. A `thoughtMemory` made here
/// carries `memories` and `incubation` empty beside it, since the persona-state schema requires all three.
fn short_term(state: &mut Value) -> &mut Vec<Value> {
    if !state["thoughtMemory"].is_object() {
        state["thoughtMemory"] = json!({ "shortTerm": [], "memories": [], "incubation": [] });
    }
    if !state["thoughtMemory"]["shortTerm"].is_array() {
        state["thoughtMemory"]["shortTerm"] = json!([]);
    }
    state["thoughtMemory"]["shortTerm"].as_array_mut().expect("shortTerm is an array")
}

#[cfg(test)]
mod tests;
