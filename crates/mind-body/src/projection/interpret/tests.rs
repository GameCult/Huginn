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
    Heard { room: None, lines: vec![], people: vec!["operator".into()], operators: vec!["@meta:gamecult.org".into()], minds: vec![DERU.into()], identity_visible: true, acts: None }
}

fn state() -> Value {
    let mut state = crate::projection::harness::tests::control();
    state["candidateActions"]["actions"] = json!([{ "id": "ca-1", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "waiting", "riskLevel": "low", "target": { "kind": "self", "id": "eureka" }, "summary": "Tobiah means to ask Deru about the crossword.", "createdAt": "2026-11-19T10:00:00Z", "updatedAt": "2026-11-19T10:00:00Z" }]);
    state
}

#[test]
fn each_half_schema_names_its_sections_and_closes_every_object() {
    for (half, sections) in HALVES.iter().enumerate() {
        let schema: Value = serde_json::from_str(&schema(half)).unwrap();
        let mut families: Vec<&str> = schema["properties"].as_object().unwrap().keys().map(String::as_str).collect();
        families.sort_unstable();
        let mut wanted = sections.to_vec();
        wanted.sort_unstable();
        assert_eq!(families, wanted);
        assert!(closed(&schema));
    }
}

fn closed(value: &Value) -> bool {
    match value {
        Value::Object(map) => (map.get("type") != Some(&json!("object")) || map.get("additionalProperties") == Some(&json!(false))) && map.values().all(closed),
        Value::Array(items) => items.iter().all(closed),
        _ => true,
    }
}

#[test]
fn the_calls_are_schema_turns_and_the_index_gives_ids_and_words_never_numbers() {
    let model = Answers(r#"{"people":{"bonds":[{"person":"deru","trust":"up"}]}}"#, RefCell::default());
    let mut heard = heard();
    heard.people = people(&state(), &heard, "Deru is on her mind.", "She thinks of him.");
    assert!(heard.people.contains(&"deru".to_owned()), "a bonded person the narration names is named: {:?}", heard.people);
    let (deltas, _) = super::deltas(&model, "claude-haiku-5-5", "r1", &state(), &heard, "Deru is on her mind.", "He thinks of the heron.").unwrap();
    assert_eq!(deltas.people.bonds[0].trust.as_deref(), Some("up"));
    let calls = model.1.borrow();
    assert_eq!(calls.len(), 2, "two halves");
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

/// Every property that is not in its object's `required`, summed over every nested object: what the API grammar compiler counts.
fn optional_properties(schema: &Value) -> usize {
    match schema {
        Value::Object(map) => {
            let required: Vec<&str> = map.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            let own = map.get("properties").and_then(Value::as_object).map_or(0, |properties| properties.keys().filter(|name| !required.contains(&name.as_str())).count());
            own + map.values().map(optional_properties).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(optional_properties).sum(),
        _ => 0,
    }
}

#[test]
fn each_half_schema_stays_under_the_api_limit_of_optional_properties() {
    for half in 0..2 {
        let schema: Value = serde_json::from_str(&schema(half)).unwrap();
        let optional = optional_properties(&schema);
        assert!(optional <= 24, "the API refuses more than 24 optional properties in a schema; half {half} has {optional}");
    }
}

#[test]
fn an_answer_with_every_container_empty_moves_nothing() {
    let empty = r#"{"notes":{"remember":[],"settle":[],"wonder":[]},"people":{"bonds":[],"reads":[]},"feeling":{"feelings":[],"mood":{}},"drives":{"needs":[],"pressures":[]},"self":{"stances":[],"identity":{"presentation":{},"values":[]}},"intend":{"add":[],"ready":[],"drop":[]}}"#;
    let model = Answers(empty, RefCell::default());
    let (deltas, _) = super::deltas(&model, "claude-haiku-5-5", "r1", &state(), &heard(), "n", "p").unwrap();
    assert_eq!(deltas, Deltas::default());
    let now = "2026-12-01T19:00:00Z".parse().unwrap();
    let (next, applied) = apply_commit(&state(), &deltas, &heard(), "k", now);
    let (absent, none) = apply_commit(&state(), &serde_json::from_str::<Deltas>("{}").unwrap(), &heard(), "k", now);
    assert!(applied.changes.is_empty() && applied.refused.is_empty() && applied.identity.is_empty(), "{:?}", applied.changes);
    assert_eq!((next, applied.changes.len()), (absent, none.changes.len()), "empty containers mean what absent ones meant");
}

#[test]
fn the_halves_are_disjoint_and_cover_every_deltas_section() {
    // Naming every field makes a section added to `Deltas` a compile error here, so it must be placed in a half.
    let Deltas { notes: _, people: _, feeling: _, drives: _, identity: _, intend: _ } = Deltas::default();
    let mut every: Vec<&str> = HALVES.iter().flatten().copied().collect();
    every.sort_unstable();
    assert_eq!(every, ["drives", "feeling", "intend", "notes", "people", "self"], "each section is in exactly one half");
}

/// A model that answers A and B by their request ids, failing the one named in `fail`, and keeps what it was asked.
struct Split<'a> {
    fail: Option<&'a str>,
    asked: RefCell<Vec<(String, String, Option<String>)>>,
}

fn spent(input: u64) -> Option<Spent> {
    Some(Spent { model: "claude-haiku-5-5".into(), input_tokens: input, output_tokens: 1, cache_read_tokens: 0, cache_write_tokens: 0, reasoning_tokens: None })
}

impl Model for Split<'_> {
    fn ask(&self, request_id: &str, _model: &str, prompt: &str, schema: Option<&str>) -> Result<Answer, Failed> {
        self.asked.borrow_mut().push((request_id.to_owned(), prompt.to_owned(), schema.map(str::to_owned)));
        let half = request_id.rsplit('-').next().unwrap();
        if self.fail == Some(half) {
            return Err(Failed { reason: format!("{half} failed"), outage: false, usage: spent(10) });
        }
        let text = match half {
            "a" => r#"{"notes":{"remember":[{"text":"Tobiah heard good evening.","about":[]}],"settle":[],"wonder":[]},"people":{"bonds":[{"person":"deru","trust":"up"}],"reads":[]},"feeling":{"feelings":[],"mood":{"valence":"up"}}}"#,
            _ => r#"{"drives":{"needs":[{"id":"need-an-audience","toward":"met"}],"pressures":[]},"self":{"stances":[{"principle":"candour","summary":"Say what she does not know."}],"identity":{"publicName":"Eureka","presentation":{},"values":[]}},"intend":{"add":[],"ready":[],"drop":["ca-1"]}}"#,
        };
        Ok(Answer { text: text.to_owned(), usage: spent(if half == "a" { 100 } else { 200 }) })
    }
}

#[test]
fn both_halves_are_asked_and_merge_into_one_deltas_with_both_costs() {
    let model = Split { fail: None, asked: RefCell::default() };
    let (deltas, usage) = super::deltas(&model, "claude-haiku-5-5", "r1", &state(), &heard(), "n", "p").unwrap();
    assert_eq!(deltas.notes.remember.len(), 1);
    assert_eq!(deltas.people.bonds[0].trust.as_deref(), Some("up"));
    assert_eq!(deltas.feeling.mood.valence.as_deref(), Some("up"));
    assert_eq!(deltas.drives.needs[0].toward, "met");
    assert_eq!(deltas.intend.drop, ["ca-1"]);
    assert_eq!(deltas.identity.stances[0].principle, "candour", "the second half's self section survives the merge");
    assert_eq!(deltas.identity.identity.public_name.as_deref(), Some("Eureka"));
    assert_eq!(usage.unwrap().input_tokens, 300);
    let asked = model.asked.borrow();
    assert_eq!(asked.iter().map(|(id, ..)| id.as_str()).collect::<Vec<_>>(), ["r1-a", "r1-b"]);
    for (half, (_, prompt, schema)) in asked.iter().enumerate() {
        assert!(prompt.ends_with(&format!("This call answers only these sections: {}.", HALVES[half].join(", "))), "{prompt}");
        assert_eq!(schema.as_deref(), Some(super::schema(half).as_str()));
    }
}

#[test]
fn a_failed_half_fails_the_whole_and_puts_nothing() {
    for (fail, cost) in [("a", 10), ("b", 110)] {
        let model = Split { fail: Some(fail), asked: RefCell::default() };
        let failed = super::deltas(&model, "claude-haiku-5-5", "r1", &state(), &heard(), "n", "p").unwrap_err();
        assert_eq!(failed.reason, format!("{fail} failed"));
        assert_eq!(failed.usage.unwrap().input_tokens, cost, "the usage of every call made, summed");
        let store = Puts(RefCell::default());
        let now = "2026-12-01T19:00:00Z".parse().unwrap();
        let run = interpret_and_put(&model, "claude-haiku-5-5", "r1", &store, &Slug("eureka".to_owned()), &state(), &heard(), "n", "p", "w1", now, &|| now, &|_| Ok(()));
        assert!(run.put.is_none() && run.row["status"] == "error" && store.0.borrow().is_empty(), "{}", run.row);
    }
}

/// A store that keeps every state put into it.
struct Puts(RefCell<Vec<Value>>);

impl crate::projection::PersonaSource for Puts {
    fn persona(&self) -> anyhow::Result<(Value, String)> {
        Ok((state(), "receipt".into()))
    }
}

impl PersonaStore for Puts {
    fn put(&self, state: &Value, _: Option<&str>, _: &str) -> anyhow::Result<Put> {
        self.0.borrow_mut().push(state.clone());
        Ok(Put::Committed)
    }
}

#[test]
fn both_halves_answered_make_one_put() {
    let model = Split { fail: None, asked: RefCell::default() };
    let store = Puts(RefCell::default());
    let now = "2026-12-01T19:00:00Z".parse().unwrap();
    let run = interpret_and_put(&model, "claude-haiku-5-5", "r1", &store, &Slug("eureka".to_owned()), &state(), &heard(), "n", "p", "w1", now, &|| now, &|_| Ok(()));
    assert_eq!(store.0.borrow().len(), 1, "{}", run.row);
    assert_eq!(model.asked.borrow().len(), 2);
}

/// Prints each half schema as JSON from the real code, for a live check against the API: `cargo test -p mind-body --lib
/// print_half_schemas -- --ignored --nocapture`. Not a behaviour test.
#[test]
#[ignore = "prints the half schemas for a live API check"]
fn print_half_schemas() {
    for half in 0..2 {
        println!("HALF{half} {}", schema(half));
    }
}

/// Her agent's acts reach the prompt between the index and the narration, one line per tool call, beside her open intentions with
/// their ids; a wake with no agent (the simulator) carries no acts section, and an agent that did nothing says so.
#[test]
fn the_prompt_carries_this_wakes_acts_and_her_open_intentions_with_their_ids() {
    use crate::projection::agent::Status;
    let receipts = [
        Receipt::new("shell", Status::Ok, json!({ "command": "ls  /opt/aetheria/..", "exit": 0, "stdout_tail": "Aetheria\nCultLib\n", "stderr_tail": "" })),
        Receipt::new("read", Status::Refused, json!({ "kind": "repo", "target": "Aetheria", "why": "nothing can be read from here" })),
        Receipt::new("say", Status::Ok, json!({ "room": "minds", "text": "Found it.", "event": "$e1" })),
    ];
    let mut heard = heard();
    heard.acts = Some(acts_of(&receipts));
    let asked = prompt(&state(), &heard, "n", "p", 1);
    let acts = asked.split("\nACTS\n").nth(1).unwrap().split("NARRATION").next().unwrap();
    assert_eq!(acts.trim_end(), "- shell ok: \"ls /opt/aetheria/..\" -> exit 0, \"Aetheria CultLib\"\n- read refused: \"repo\" \"Aetheria\" -> nothing can be read from here\n- say ok: \"minds\" \"Found it.\"");
    let index = asked.split("INDEX\n").nth(1).unwrap().split("ACTS").next().unwrap();
    assert!(index.contains("intentions:\n- ca-1: Tobiah means to ask Deru about the crossword."), "{index}");
    assert!(asked.contains("An act that carried out an intention settles it: drop it by id."), "{asked}");
    assert!(!asked.contains("failed at it") && asked.contains("name its id under ready, do not add it again"), "a failure alone retires nothing; a ready re-add goes by id: {asked}");

    heard.acts = Some(vec![]);
    assert!(prompt(&state(), &heard, "n", "p", 1).contains("\nACTS\nHer agent made no tool call.\n\nNARRATION"));
    heard.acts = None;
    assert!(!prompt(&state(), &heard, "n", "p", 1).contains("\nACTS\n"), "no agent ran, so no acts section");
}
