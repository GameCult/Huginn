//! The Interpreter (map 16.38.7): one cheap, fast schema call that reads her monologue, her narration and her prose, and answers
//! `Deltas`, the directions her state moved, in six families. It never writes state and never says how far: `commit::apply` owns
//! every change and every bound. It is told what can change by an index of the ids and current words of her notes, wonderings,
//! needs, pressures, stances, values, intentions and the bonds of the people present or named this wake; it is shown no number,
//! only words, so a direction is all it can give.

use chrono::{DateTime, Utc};
use eureka_pipeline::Slug;
use huginn_mind::persona::validate_document;
use serde_json::{Value, json};

use super::commit::{Applied, Deltas, Heard, apply as apply_commit};
use super::agent::Receipt;
use super::narrate::{Failed, Model, Spent};
use super::select::{clip, forms, text, voiced};
use super::turn::Taken;
use super::{PersonaStore, Put};

/// What the index shows of one item's words.
const ITEM_BYTES: usize = 240;
/// The fewest letters of a name that can be found named in her monologue.
const NAME_MIN: usize = 3;

/// The frame of the call. `{name}` and her pronouns are filled by code, so one text serves every Mind.
const FRAME: &str = "You are a private Interpreter. {name} has just lived a moment. Below is what the moment was like for {obj} (the narration), what {subj} thought about it (the thought), what {poss} agent did in it when it acted (the acts), and an index of what in {poss} state can change.

Say which way {poss} state moved, as one JSON object of the schema. Give every section and every list the schema asks for: an empty list [] or empty object {} says nothing moved there, and all of them empty is the usual answer. Change only what the thought shows moved. You give directions, never numbers: say up or down, and the commit decides how far. Use only the ids in the index; you make no need and no pressure.

Write every text you give in the third person, about {name}, in words of your own. Never carry another person's words from the room into a text: say what happened, not what they said.

- notes: remember what {subj} would want to still know later (at most four); settle a note or a wondering that this moment closed (into resolved) or made a lasting memory (into memory); wonder when something stays open.
- people: bonds move trust, tension or closeness up or down for someone present or named; a summary of a bond changes only with a why. reads are how {subj} reads someone's state right now, with how sure {subj} {be}.
- feeling: feelings are named feelings with a strength from 0 to 1 and what they are about; mood moves valence, arousal or dominance up or down.
- drives: a need or pressure goes up, down, or met (need) or eased (pressure).
- self: a stance or value changes only when the thought shows {obj} changing {poss} mind about who {subj} {be}; it is rare.
- intend: something {subj} means to do, within a week; a short third-person sentence, when it will be due in hours, and later or ready. Name an intention from the index as ready or drop it. An act that carried out an intention settles it: drop it by id. An intention already in the index is not added again in other words; to make an open intention ready, name its id under ready, do not add it again.";

/// The sections each of the Interpreter's two calls answers. The API refuses a grammar that compiles too large, which all six
/// sections in one schema are, so the answer is two strict calls whose halves together cover every `Deltas` section.
pub(crate) const HALVES: [[&str; 3]; 2] = [["notes", "people", "feeling"], ["drives", "self", "intend"]];

/// The schema of one half of the answer (`HALVES[half]`). The API also refuses more than 24 optional properties per schema, so
/// every section and every list is required and an empty `[]` or `{}` says nothing moved there; only scalars whose absence
/// carries meaning stay optional.
pub(crate) fn schema(half: usize) -> String {
    let text = || json!({ "type": "string" });
    let number = || json!({ "type": "number" });
    let direction = || json!({ "type": "string", "enum": ["up", "down"] });
    let strings = || json!({ "type": "array", "items": text() });
    let list = |item: Value| json!({ "type": "array", "items": item });
    let object = |properties: Value, required: &[&str]| json!({ "type": "object", "additionalProperties": false, "properties": properties, "required": required });
    // An object whose every property is required: its sections and lists, which say nothing by being empty.
    let whole = |properties: Value| {
        let required: Vec<String> = properties.as_object().into_iter().flatten().map(|(name, _)| name.clone()).collect();
        json!({ "type": "object", "additionalProperties": false, "properties": properties, "required": required })
    };
    let mut sections = json!({
        "notes": whole(json!({
            "remember": list(object(json!({ "text": text(), "about": strings(), "importance": number(), "private": { "type": "boolean" } }), &["text", "about"])),
            "settle": list(object(json!({ "id": text(), "into": { "type": "string", "enum": ["resolved", "memory"] } }), &["id", "into"])),
            "wonder": list(object(json!({ "text": text(), "about": strings() }), &["text", "about"])),
        })),
        "people": whole(json!({
            "bonds": list(object(json!({ "person": text(), "trust": direction(), "tension": direction(), "closeness": direction(), "kind": text(), "summary": text(), "why": text() }), &["person"])),
            "reads": list(object(json!({ "person": text(), "kind": text(), "summary": text(), "confidence": number() }), &["person", "kind", "summary"])),
        })),
        "feeling": whole(json!({
            "feelings": list(object(json!({ "name": text(), "strength": number(), "about": text() }), &["name", "strength"])),
            "mood": object(json!({ "valence": direction(), "arousal": direction(), "dominance": direction() }), &[]),
        })),
        "drives": whole(json!({
            "needs": list(object(json!({ "id": text(), "toward": { "type": "string", "enum": ["up", "down", "met"] } }), &["id", "toward"])),
            "pressures": list(object(json!({ "id": text(), "toward": { "type": "string", "enum": ["up", "down", "eased"] } }), &["id", "toward"])),
        })),
        "self": whole(json!({
            "stances": list(object(json!({ "id": text(), "principle": text(), "summary": text() }), &["principle", "summary"])),
            "identity": object(json!({
                "publicName": text(),
                "publicDescription": text(),
                "presentation": object(json!({ "voiceSummary": text(), "pronouns": text() }), &[]),
                "values": list(object(json!({ "id": text(), "label": text(), "summary": text(), "priority": number() }), &["label", "summary"])),
            }), &["presentation", "values"]),
        })),
        "intend": whole(json!({
            "add": list(object(json!({ "summary": text(), "target": text(), "urgency": number(), "expires_in_hours": { "type": "integer" }, "readiness": { "type": "string", "enum": ["later", "ready"] } }), &["summary", "expires_in_hours"])),
            "ready": strings(),
            "drop": strings(),
        })),
    });
    let sections = sections.as_object_mut().expect("sections are an object");
    let mine: serde_json::Map<String, Value> = HALVES[half].iter().map(|name| ((*name).to_owned(), sections.remove(*name).expect("every half names a section"))).collect();
    whole(Value::Object(mine)).to_string()
}

/// The keys of the people this wake can name: those present, and any she has a bond with whose name or handle her narration or
/// thought uses.
pub(crate) fn people(state: &Value, heard: &Heard, narration: &str, prose: &str) -> Vec<String> {
    let said = format!("{narration}\n{prose}").to_lowercase();
    let words: Vec<&str> = said.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).collect();
    let mut out = heard.people.clone();
    for bond in state["affect"]["socialBonds"].as_array().into_iter().flatten().filter(|bond| bond["object"]["kind"] == "person") {
        let key = heard.key_of(bond["object"]["id"].as_str().unwrap_or_default());
        let names = [key.trim_start_matches('@').split(':').next().unwrap_or_default().to_owned(), text(bond, &["object", "label"]).to_lowercase()];
        if names.iter().any(|name| name.chars().count() >= NAME_MIN && words.contains(&name.as_str())) && !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// What can change, as the Interpreter reads it: ids and words, never numbers.
fn index(state: &Value, heard: &Heard) -> String {
    let mut out = String::new();
    let mut section = |title: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            out.push_str(&format!("{title}:\n{}\n\n", lines.join("\n")));
        }
    };
    let item = |entry: &Value| format!("- {}: {}", text(entry, &["id"]), clip(text(entry, &["summary"]).trim(), ITEM_BYTES));
    let open = |list: &[&str], open: &[&str]| -> Vec<String> { state[list[0]][list[1]].as_array().into_iter().flatten().filter(|entry| entry["status"].as_str().is_some_and(|status| open.contains(&status))).map(item).collect() };
    section("notes", open(&["thoughtMemory", "shortTerm"], &["active", "draft", "cooling"]));
    section("wonderings", open(&["thoughtMemory", "incubation"], &["active", "draft", "cooling"]));
    section("needs", open(&["affect", "needs"], &["active", "cooling", "draft"]));
    section("pressures", open(&["agencyPressure", "pressures"], &["active", "cooling", "draft"]));
    section("stances", open(&["affect", "doctrineStances"], &["active", "draft", "cooling"]).into_iter().collect());
    section("values", state["values"].as_array().into_iter().flatten().map(|value| format!("- {}: {}", text(value, &["id"]), clip(text(value, &["label"]).trim(), ITEM_BYTES))).collect());
    section("intentions", state["candidateActions"]["actions"].as_array().into_iter().flatten().filter(|action| action["customActionType"] == "intention" && action["status"] == "active").map(item).collect());
    let bonds = state["affect"]["socialBonds"].as_array().into_iter().flatten().filter(|bond| bond["object"]["kind"] == "person" && heard.people.contains(&heard.key_of(bond["object"]["id"].as_str().unwrap_or_default())));
    section("bonds", bonds.map(|bond| format!("- {}: {}", heard.key_of(text(bond, &["object", "id"])), clip(text(bond, &["summary"]).trim(), ITEM_BYTES))).collect());
    section("people here or named, with no bond yet", heard.people.iter().filter(|person| !state["affect"]["socialBonds"].as_array().into_iter().flatten().any(|bond| heard.key_of(text(bond, &["object", "id"])) == **person)).map(|person| format!("- {person}")).collect());
    out.trim_end().to_owned()
}

/// What a line of the acts shows of one target or gist.
const ACT_BYTES: usize = 160;

/// One line for each tool call her agent made this wake, in order, from its receipts: the tool, the status the executor
/// gave, the target or words the call carried, and the gist of what came of it.
pub(crate) fn acts_of(receipts: &[Receipt]) -> Vec<String> {
    receipts
        .iter()
        .map(|receipt| {
            let fields = receipt.fields();
            let said = |key: &str| fields.get(key).and_then(Value::as_str).map(|words| words.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|words| !words.is_empty());
            let quoted = |words: String| Value::String(clip(&words, ACT_BYTES)).to_string();
            let target: Vec<String> = ["kind", "room"].iter().filter_map(|key| said(key)).chain(["command", "target", "text", "what"].iter().find_map(|key| said(key))).map(quoted).collect();
            let gist = ["why", "failure", "refusal", "cap"].iter().find_map(|key| said(key)).or_else(|| {
                let out = ["stdout_tail", "stderr_tail"].iter().find_map(|key| said(key));
                match (fields.get("exit").and_then(Value::as_i64), out) {
                    (Some(exit), Some(out)) => Some(format!("exit {exit}, {}", quoted(out))),
                    (Some(exit), None) => Some(format!("exit {exit}")),
                    (None, _) => fields.get("bytes").and_then(Value::as_u64).map(|bytes| format!("{bytes} bytes")),
                }
            });
            let status = receipt.json()["status"].as_str().unwrap_or_default().to_owned();
            format!("- {} {status}: {}{}", receipt.tool(), target.join(" "), gist.map_or_else(String::new, |gist| format!(" -> {}", clip(&gist, ACT_BYTES * 2))))
        })
        .collect()
}

/// The prompt's ACTS section, closed by its blank line: none when no agent ran this wake.
fn acts_section(heard: &Heard) -> String {
    match heard.acts.as_deref() {
        None => String::new(),
        Some([]) => "ACTS\nHer agent made no tool call.\n\n".to_owned(),
        Some(lines) => format!("ACTS\n{}\n\n", lines.join("\n")),
    }
}

/// The prompt: the frame in her pronouns, the index, then the narration and what she thought, fenced as data, and last the
/// sections this call answers (`HALVES[half]`).
fn prompt(state: &Value, heard: &Heard, narration: &str, prose: &str, half: usize) -> String {
    let name = match text(state, &["publicName"]).trim() {
        "" => "She",
        name => name,
    };
    let frame = voiced(&FRAME.replace("{name}", name), forms(state));
    format!("{frame}\n\nINDEX\n{}\n\n{}NARRATION\n{narration}\n\nTHOUGHT\n{prose}\n\nThis call answers only these sections: {}.", index(state, heard), acts_section(heard), HALVES[half].join(", "))
}

/// Two calls' costs as one; either may have none.
fn together(first: Option<Spent>, second: Option<Spent>) -> Option<Spent> {
    match (first, second) {
        (Some(a), Some(b)) => Some(Spent { model: a.model, input_tokens: a.input_tokens + b.input_tokens, output_tokens: a.output_tokens + b.output_tokens, cache_read_tokens: a.cache_read_tokens + b.cache_read_tokens, cache_write_tokens: a.cache_write_tokens + b.cache_write_tokens, reasoning_tokens: match (a.reasoning_tokens, b.reasoning_tokens) { (None, None) => None, (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)) } }),
        (a, b) => a.or(b),
    }
}

/// Two strict calls of `model` over her narration and prose, `{request_id}-a` and `{request_id}-b`, each answering one half of the
/// sections (`HALVES`): the deltas they answer merged, and what both cost. A failed call, or an answer that is not the contract,
/// is a failure of the whole and moves nothing; its usage is both calls' so far.
pub(crate) fn deltas(model: &dyn Model, model_name: &str, request_id: &str, state: &Value, heard: &Heard, narration: &str, prose: &str) -> Result<(Deltas, Option<Spent>), Failed> {
    let call = |half: usize, suffix: &str| -> Result<(Deltas, Option<Spent>), Failed> {
        let answer = model.ask(&format!("{request_id}-{suffix}"), model_name, &prompt(state, heard, narration, prose, half), Some(&schema(half)))?;
        match serde_json::from_str::<Deltas>(&answer.text) {
            Ok(deltas) => Ok((deltas, answer.usage)),
            Err(_) => Err(Failed { reason: "the Interpreter's answer is not the delta contract".into(), outage: false, usage: answer.usage }),
        }
    };
    let (first, spent_a) = call(0, "a")?;
    let (second, spent_b) = call(1, "b").map_err(|failed| Failed { usage: together(spent_a.clone(), failed.usage), ..failed })?;
    let merged = Deltas { notes: first.notes, people: first.people, feeling: first.feeling, drives: second.drives, identity: second.identity, intend: second.intend };
    Ok((merged, together(spent_a, spent_b)))
}

/// The `updatedAt` a put carries: the time of the put, and strictly later than the one stored, which the daemon requires
/// (P5). A write by Self or Life during her turn is stamped after the turn began, so the turn's own start time would be
/// refused.
fn stamp_after(now: DateTime<Utc>, stored: Option<&str>) -> String {
    let floor = stored.and_then(|text| DateTime::parse_from_rfc3339(text).ok()).map(|at| at.with_timezone(&Utc) + chrono::Duration::milliseconds(1));
    floor.map_or(now, |floor| now.max(floor)).to_rfc3339()
}

/// A put that landed: what was applied, and how the put went (`committed`, or `stale_reapplied` when
/// her state moved under it and the same deltas were applied to the state as it then stood).
pub(crate) struct Landed {
    pub applied: Applied,
    pub put: &'static str,
}

/// A put that did not land: what the last attempt would have applied, and why nothing was put.
pub(crate) struct Missed {
    pub applied: Applied,
    pub why: String,
    /// The put's own call failed, so whether the store committed is not known; a refusal or a stale answer is known not to have.
    pub unknown: bool,
}

/// The deltas of `turn` applied to her state and put under the `updatedAt` she was read at (`read`, the state the wake began
/// from). Each attempt applies, stamps (P5), validates the whole document against the schema and only then puts: a state the
/// schema refuses is never put. A stale put reads her again and applies the same deltas to the state as it stands, so what Self
/// or Life put in between survives, and puts once more.
pub(crate) fn put_applied(store: &dyn PersonaStore, read: &Value, turn: &Taken, key: &str, now: DateTime<Utc>, clock: &dyn Fn() -> DateTime<Utc>, ahead: &dyn Fn(&Applied) -> std::result::Result<(), String>) -> std::result::Result<Landed, Missed> {
    let attempt = |from: &Value| -> (std::result::Result<Value, String>, Applied) {
        let (mut next, applied) = apply_commit(from, turn.deltas, turn.heard, key, now);
        next["updatedAt"] = json!(stamp_after(clock(), from.get("updatedAt").and_then(Value::as_str)));
        match validate_document(turn.instance, &next) {
            Ok(_) => (Ok(next), applied),
            Err(refusal) => (Err(format!("the schema refuses the state: {refusal}")), applied),
        }
    };
    let (next, applied) = attempt(read);
    let next = next.map_err(|why| Missed { applied: applied.clone(), why, unknown: false })?;
    ahead(&applied).map_err(|why| Missed { applied: applied.clone(), why, unknown: false })?;
    match store.put(&next, read.get("updatedAt").and_then(Value::as_str), key) {
        Ok(Put::Committed) => return Ok(Landed { applied, put: "committed" }),
        Ok(Put::Stale) => {}
        Ok(Put::Refused(why)) => return Err(Missed { applied, why, unknown: false }),
        Err(fault) => return Err(Missed { applied, why: format!("{fault:#}"), unknown: true }),
    }
    let (fresh, _) = store.persona().map_err(|fault| Missed { applied: applied.clone(), why: format!("her state was not read again: {fault:#}"), unknown: false })?;
    let (next, applied) = attempt(&fresh);
    let next = next.map_err(|why| Missed { applied: applied.clone(), why, unknown: false })?;
    ahead(&applied).map_err(|why| Missed { applied: applied.clone(), why, unknown: false })?;
    match store.put(&next, fresh.get("updatedAt").and_then(Value::as_str), key) {
        Ok(Put::Committed) => Ok(Landed { applied, put: "stale_reapplied" }),
        Ok(Put::Stale) => Err(Missed { applied, why: "stale again".to_owned(), unknown: false }),
        Ok(Put::Refused(why)) => Err(Missed { applied, why, unknown: false }),
        Err(fault) => Err(Missed { applied, why: format!("{fault:#}"), unknown: true }),
    }
}


/// What the Interpreter hears of a wake (`Heard`): the wake's room, the bodies of the lines her packet showed and any held lines
/// the caller adds, what her agent did this wake (none when no agent ran), and the people present or named. The one derivation, the drain's and the simulator's alike.
#[allow(clippy::too_many_arguments)]
pub(crate) fn heard_of(state: &Value, packet: &Value, room: &str, held: impl IntoIterator<Item = String>, operators: &[String], minds: &[String], identity_visible: bool, acts: Option<&[Receipt]>, narration: &str, prose: &str) -> Heard {
    let mut heard = Heard {
        acts: acts.map(acts_of),
        room: packet["room"].as_str().or(Some(room)).map(str::to_owned),
        lines: packet["bodies"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).chain(held).collect(),
        people: vec![],
        operators: operators.to_vec(),
        minds: minds.to_vec(),
        identity_visible,
    };
    heard.people = packet["people"].as_array().into_iter().flatten().filter_map(|pair| pair[1].as_str()).map(|sender| heard.key_of(sender)).collect();
    heard.people = people(state, &heard, narration, prose);
    heard
}

/// One Interpreter step: the call over her narration and prose, its deltas applied and put once through `store` (`put_applied`),
/// and the receipt row's body. `put` is none when the call gave no deltas, so nothing was put. The drain writes the row to her
/// trace and posts an identity change; the simulator reports it and keeps the state its store holds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn interpret_and_put(model: &dyn Model, model_name: &str, request: &str, store: &dyn PersonaStore, instance: &Slug, state: &Value, heard: &Heard, narration: &str, prose: &str, stem: &str, now: DateTime<Utc>, clock: &dyn Fn() -> DateTime<Utc>, ahead: &dyn Fn(&Applied) -> std::result::Result<(), String>) -> Interpreted {
    match deltas(model, model_name, request, state, heard, narration, prose) {
        Err(failed) => Interpreted { row: json!({ "kind": "interpreter", "status": "error", "put": "none", "error": failed.reason, "usage": failed.usage, "put_refused": true }), put: None },
        Ok((deltas, usage)) => {
            let put = put_applied(store, state, &Taken { deltas: &deltas, heard, instance }, stem, now, clock, ahead);
            let row = match &put {
                Ok(landed) => json!({ "kind": "interpreter", "status": "ok", "put": landed.put, "applied": landed.applied.changes, "refused": landed.applied.refused, "pruned": landed.applied.pruned, "usage": usage }),
                Err(missed) => json!({ "kind": "interpreter", "status": "error", "put": "refused", "error": missed.why, "applied": missed.applied.changes, "refused": missed.applied.refused, "usage": usage, "put_refused": true }),
            };
            Interpreted { row, put: Some(put) }
        }
    }
}

/// What `interpret_and_put` made.
pub(crate) struct Interpreted {
    pub row: Value,
    pub put: Option<std::result::Result<Landed, Missed>>,
}

#[cfg(test)]
mod tests;
