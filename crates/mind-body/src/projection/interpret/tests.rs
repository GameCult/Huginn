use std::cell::RefCell;

use super::*;
use crate::projection::Answer;

const DERU: &str = "@deru:gamecult.org";

/// A model that answers `text` and keeps what it was asked.
struct Answers(&'static str, RefCell<Vec<(String, Option<String>)>>);

impl Model for Answers {
    fn ask(&self, _request_id: &str, _model: &str, prompt: &str, schema: Option<&str>) -> Result<Answer, Failed> {
        self.1.borrow_mut().push((prompt.to_owned(), schema.map(str::to_owned)));
        Ok(Answer { text: self.0.to_owned(), usage: None })
    }
}

fn heard() -> Heard {
    Heard { room: None, lines: vec![], people: vec!["operator".into()], operators: vec!["@meta:gamecult.org".into()], minds: vec![DERU.into()], identity_visible: true }
}

fn state() -> Value {
    let mut state = crate::projection::harness::tests::control();
    state["candidateActions"]["actions"] = json!([{ "id": "ca-1", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "waiting", "riskLevel": "low", "target": { "kind": "self", "id": "eureka" }, "summary": "Tobiah means to ask Deru about the crossword.", "createdAt": "2026-11-19T10:00:00Z", "updatedAt": "2026-11-19T10:00:00Z" }]);
    state
}

#[test]
fn the_schema_names_the_six_families_and_closes_every_object() {
    let schema: Value = serde_json::from_str(&schema()).unwrap();
    let families: Vec<&str> = schema["properties"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(families, ["drives", "feeling", "intend", "notes", "people", "self"]);
    fn closed(value: &Value) -> bool {
        match value {
            Value::Object(map) => (map.get("type") != Some(&json!("object")) || map.get("additionalProperties") == Some(&json!(false))) && map.values().all(closed),
            Value::Array(items) => items.iter().all(closed),
            _ => true,
        }
    }
    assert!(closed(&schema));
}

#[test]
fn the_call_is_one_schema_turn_and_the_index_gives_ids_and_words_never_numbers() {
    let model = Answers(r#"{"people":{"bonds":[{"person":"deru","trust":"up"}]}}"#, RefCell::default());
    let mut heard = heard();
    heard.people = people(&state(), &heard, "Deru is on her mind.", "She thinks of him.");
    assert!(heard.people.contains(&"deru".to_owned()), "a bonded person the narration names is named: {:?}", heard.people);
    let (deltas, _) = super::deltas(&model, "claude-haiku-5-5", "r1", &state(), &heard, "Deru is on her mind.", "He thinks of the heron.").unwrap();
    assert_eq!(deltas.people.bonds[0].trust.as_deref(), Some("up"));
    let calls = model.1.borrow();
    assert_eq!(calls.len(), 1);
    let (prompt, schema) = &calls[0];
    assert!(schema.is_some());
    let index = prompt.split("INDEX\n").nth(1).unwrap().split("NARRATION").next().unwrap();
    for wanted in ["need-an-audience", "stance-slow-is-kind", "w-clue-for-heron", "ca-1", "deru: ", "value-unhurried"] {
        assert!(index.contains(wanted), "{wanted} in {index}");
    }
    assert!(!index.contains("0."), "no numbers in the index: {index}");
    assert!(prompt.contains("Tobiah Fenn"), "she is named, in her pronouns: {prompt}");
}

#[test]
fn an_answer_that_is_not_the_contract_is_a_failure_with_its_cost() {
    let model = Answers("not json", RefCell::default());
    let failed = super::deltas(&model, "claude-haiku-5-5", "r1", &state(), &heard(), "n", "p").unwrap_err();
    assert!(!failed.outage);
    let model = Answers(r#"{"notes":{"remember":[{"text":7}]}}"#, RefCell::default());
    assert!(super::deltas(&model, "claude-haiku-5-5", "r1", &state(), &heard(), "n", "p").is_err());
    let nothing = Answers("{}", RefCell::default());
    assert_eq!(super::deltas(&nothing, "claude-haiku-5-5", "r1", &state(), &heard(), "n", "p").unwrap().0, Deltas::default());
}
