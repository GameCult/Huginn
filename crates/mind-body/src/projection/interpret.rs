//! The Interpreter (map 16.38.7): one cheap, fast schema call that reads her monologue, her narration and her prose, and answers
//! `Deltas`, the directions her state moved, in six families. It never writes state and never says how far: `commit::apply` owns
//! every change and every bound. It is told what can change by an index of the ids and current words of her notes, wonderings,
//! needs, pressures, stances, values, intentions and the bonds of the people present or named this wake; it is shown no number,
//! only words, so a direction is all it can give.

use serde_json::{Value, json};

use super::commit::{Deltas, Heard};
use super::narrate::{Failed, Model, Spent};
use super::select::{clip, forms, text, voiced};

/// What the index shows of one item's words.
const ITEM_BYTES: usize = 240;
/// The fewest letters of a name that can be found named in her monologue.
const NAME_MIN: usize = 3;

/// The frame of the call. `{name}` and her pronouns are filled by code, so one text serves every Mind.
const FRAME: &str = "You are a private Interpreter. {name} has just lived a moment. Below is what the moment was like for {obj} (the narration), what {subj} thought about it (the thought), and an index of what in {poss} state can change.

Say which way {poss} state moved, as one JSON object of the schema. Every field is optional, and {} is the usual answer: change only what the thought shows moved. You give directions, never numbers: say up or down, and the commit decides how far. Use only the ids in the index; you make no need and no pressure.

Write every text you give in the third person, about {name}, in words of your own. Never carry another person's words from the room into a text: say what happened, not what they said.

- notes: remember what {subj} would want to still know later (at most four); settle a note or a wondering that this moment closed (into resolved) or made a lasting memory (into memory); wonder when something stays open.
- people: bonds move trust, tension or closeness up or down for someone present or named; a summary of a bond changes only with a why. reads are how {subj} reads someone's state right now, with how sure {subj} {be}.
- feeling: feelings are named feelings with a strength from 0 to 1 and what they are about; mood moves valence, arousal or dominance up or down.
- drives: a need or pressure goes up, down, or met (need) or eased (pressure).
- self: a stance or value changes only when the thought shows {obj} changing {poss} mind about who {subj} {be}; it is rare.
- intend: something {subj} means to do, within a week; a short third-person sentence, when it will be due in hours, and later or ready. Name an intention from the index as ready or drop it.";

/// The schema of the answer: the six families, each field optional.
pub(crate) fn schema() -> String {
    let text = || json!({ "type": "string" });
    let number = || json!({ "type": "number" });
    let direction = || json!({ "type": "string", "enum": ["up", "down"] });
    let strings = || json!({ "type": "array", "items": text() });
    let list = |item: Value| json!({ "type": "array", "items": item });
    let object = |properties: Value, required: &[&str]| json!({ "type": "object", "additionalProperties": false, "properties": properties, "required": required });
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "notes": object(json!({
                "remember": list(object(json!({ "text": text(), "about": strings(), "importance": number(), "private": { "type": "boolean" } }), &["text"])),
                "settle": list(object(json!({ "id": text(), "into": { "type": "string", "enum": ["resolved", "memory"] } }), &["id", "into"])),
                "wonder": list(object(json!({ "text": text(), "about": strings() }), &["text"])),
            }), &[]),
            "people": object(json!({
                "bonds": list(object(json!({ "person": text(), "trust": direction(), "tension": direction(), "closeness": direction(), "kind": text(), "summary": text(), "why": text() }), &["person"])),
                "reads": list(object(json!({ "person": text(), "kind": text(), "summary": text(), "confidence": number() }), &["person", "kind", "summary"])),
            }), &[]),
            "feeling": object(json!({
                "feelings": list(object(json!({ "name": text(), "strength": number(), "about": text() }), &["name", "strength"])),
                "mood": object(json!({ "valence": direction(), "arousal": direction(), "dominance": direction() }), &[]),
            }), &[]),
            "drives": object(json!({
                "needs": list(object(json!({ "id": text(), "toward": { "type": "string", "enum": ["up", "down", "met"] } }), &["id", "toward"])),
                "pressures": list(object(json!({ "id": text(), "toward": { "type": "string", "enum": ["up", "down", "eased"] } }), &["id", "toward"])),
            }), &[]),
            "self": object(json!({
                "stances": list(object(json!({ "id": text(), "principle": text(), "summary": text() }), &["principle", "summary"])),
                "identity": object(json!({
                    "publicName": text(),
                    "publicDescription": text(),
                    "presentation": object(json!({ "voiceSummary": text(), "pronouns": text() }), &[]),
                    "values": list(object(json!({ "id": text(), "label": text(), "summary": text(), "priority": number() }), &["label", "summary"])),
                }), &[]),
            }), &[]),
            "intend": object(json!({
                "add": list(object(json!({ "summary": text(), "target": text(), "urgency": number(), "expires_in_hours": { "type": "integer" }, "readiness": { "type": "string", "enum": ["later", "ready"] } }), &["summary", "expires_in_hours"])),
                "ready": strings(),
                "drop": strings(),
            }), &[]),
        },
        "required": [],
    })
    .to_string()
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

/// The prompt: the frame in her pronouns, the index, then the narration and what she thought, fenced as data.
fn prompt(state: &Value, heard: &Heard, narration: &str, prose: &str) -> String {
    let name = match text(state, &["publicName"]).trim() {
        "" => "She",
        name => name,
    };
    let frame = voiced(&FRAME.replace("{name}", name), forms(state));
    format!("{frame}\n\nINDEX\n{}\n\nNARRATION\n{narration}\n\nTHOUGHT\n{prose}", index(state, heard))
}

/// One call of `model` over her narration and prose: the deltas it answers, and what the call cost. A failed call, or an answer
/// that is not the contract, is a failure and moves nothing.
pub(crate) fn deltas(model: &dyn Model, model_name: &str, request_id: &str, state: &Value, heard: &Heard, narration: &str, prose: &str) -> Result<(Deltas, Option<Spent>), Failed> {
    let answer = model.ask(request_id, model_name, &prompt(state, heard, narration, prose), Some(&schema()))?;
    match serde_json::from_str::<Deltas>(&answer.text) {
        Ok(deltas) => Ok((deltas, answer.usage)),
        Err(_) => Err(Failed { reason: "the Interpreter's answer is not the delta contract".into(), outage: false, usage: answer.usage }),
    }
}

#[cfg(test)]
mod tests;
