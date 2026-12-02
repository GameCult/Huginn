use serde_json::{Value, json};

use super::*;

const MINDS: &str = "#minds:gamecult.org";
const META: &str = "@meta:gamecult.org";
const DERU: &str = "@deru:gamecult.org";
const KIKO: &str = "@kiko:gamecult.org";

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
}

fn now() -> DateTime<Utc> {
    at("2026-11-20T15:05:00Z")
}

/// Her control state, with the traits and lists the families write present and the notes empty.
fn state() -> Value {
    let mut state = crate::projection::harness::tests::control();
    state["thoughtMemory"]["shortTerm"] = json!([]);
    state["updatedAt"] = json!("2026-11-20T15:00:00Z");
    state
}

fn heard() -> Heard {
    Heard { room: Some(MINDS.into()), lines: vec![], people: vec!["operator".into(), "deru".into(), "kiko".into()], operators: vec![META.into()], minds: vec![DERU.into(), KIKO.into()], identity_visible: true, acts: None }
}

fn deltas(value: Value) -> Deltas {
    serde_json::from_value(value).expect("the deltas are the contract")
}

fn run(state: &Value, value: Value) -> (Value, Applied) {
    apply(state, &deltas(value), &heard(), "w1", now())
}

fn reasons(applied: &Applied) -> Vec<String> {
    applied.refused.iter().map(|refusal| refusal["reason"].as_str().unwrap().to_owned()).collect()
}

fn bond<'a>(state: &'a Value, person: &str) -> &'a Value {
    state["affect"]["socialBonds"].as_array().unwrap().iter().find(|bond| bond["object"]["id"] == person).unwrap()
}

fn valid(state: &Value) {
    huginn_mind::persona::validate_document(&eureka_pipeline::Slug("eureka".into()), state).expect("a put accepts it");
}

/// T-P2: five wakes of "tension up" move tension by at most 0.40 in all, and never past 1.
#[test]
fn t_p2_bond_step_bounded() {
    let mut state = state();
    let start = bond(&state, "kiko")["tension"].as_f64().unwrap_or_default();
    for wake in 0..5 {
        state = apply(&state, &deltas(json!({ "people": { "bonds": [{ "person": "kiko", "tension": "up" }] } })), &heard(), &format!("w{wake}"), now()).0;
    }
    let moved = bond(&state, "kiko")["tension"].as_f64().unwrap() - start;
    assert!((moved - 0.40).abs() < 1e-9 || start + 0.40 > 1.0, "{moved}");
    // Near the top it stops at 1.
    state["affect"]["socialBonds"][2]["tension"] = json!(0.95);
    let after = run(&state, json!({ "people": { "bonds": [{ "person": "kiko", "tension": "up", "trust": "down", "closeness": "up" }] } })).0;
    let kiko = bond(&after, "kiko");
    assert_eq!(kiko["tension"], 1.0);
    assert!((kiko["trust"].as_f64().unwrap() - (bond(&state, "kiko")["trust"].as_f64().unwrap() - BOND_STEP).max(0.0)).abs() < 1e-9);
    valid(&after);
}

/// T-P2: anger 0.8 set at t0 reads 0.4 at t0 + 8 h, and is removed once under 0.05.
#[test]
fn t_p2_feeling_decays() {
    let mut state = state();
    state["affect"]["moodDimensions"] = json!([{ "name": "anger", "value": 0.8, "source": "kiko", "updatedAt": "2026-11-20T07:05:00Z" }]);
    let (after, _) = run(&state, json!({}));
    assert!((after["affect"]["moodDimensions"][0]["value"].as_f64().unwrap() - 0.4).abs() < 1e-9);
    let (later, applied) = apply(&state, &Deltas::default(), &heard(), "w2", now() + Duration::hours(32));
    assert_eq!((later["affect"]["moodDimensions"].as_array().unwrap().len(), applied.pruned), (0, 1), "0.8 over five half-lives is 0.025");
    valid(&after);
}

/// A feeling is set by its strength, at most 0.35 over what is left of it, and its source is what it is about.
#[test]
fn t_p2_feeling_rises_by_a_bounded_amount() {
    let state = state();
    let (once, _) = run(&state, json!({ "feeling": { "feelings": [{ "name": "Anger", "strength": 0.9, "about": "kiko" }] } }));
    assert_eq!((once["affect"]["moodDimensions"][0]["name"].as_str(), once["affect"]["moodDimensions"][0]["value"].as_f64()), (Some("anger"), Some(0.35)));
    let (twice, _) = run(&once, json!({ "feeling": { "feelings": [{ "name": "anger", "strength": 0.9 }] } }));
    assert_eq!(twice["affect"]["moodDimensions"][0]["value"].as_f64(), Some(0.7));
    valid(&twice);
}

/// T-P2: a bond summary carrying 8 words of a heard line is refused as an echo; the rest of the deltas apply.
#[test]
fn t_p2_echo_refused() {
    let line = "tell Deru about the forty eight hour passkey cooling off period before friday";
    let heard = Heard { lines: vec![line.into()], ..heard() };
    let (after, applied) = apply(&state(), &deltas(json!({ "people": { "bonds": [{ "person": "deru", "trust": "up", "summary": "Meta asked to tell Deru about the forty eight hour passkey cooling off.", "why": "Deru was told." }] } })), &heard, "w1", now());
    assert_eq!(reasons(&applied), ["echo"]);
    let deru = bond(&after, DERU);
    assert_eq!(deru["summary"], bond(&state(), DERU)["summary"]);
    assert!((deru["trust"].as_f64().unwrap() - 0.98).abs() < 1e-9 || deru["trust"].as_f64() == Some(1.0), "the direction still applied: {}", deru["trust"]);
    // Her own words in a note pass; the same run in a note is refused as well.
    let (_, applied) = apply(&state(), &deltas(json!({ "notes": { "remember": [{ "text": "Deru owes a reply: forty eight hour passkey cooling off period before friday, Meta said." }] } })), &heard, "w1", now());
    assert_eq!(reasons(&applied), ["echo"]);
}

/// T-P2: a needs delta naming an unknown id is refused; no need is created, and the same holds for a pressure.
#[test]
fn t_p2_need_not_created() {
    let state = state();
    let (after, applied) = run(&state, json!({ "drives": { "needs": [{ "id": "need-to-be-loved", "toward": "up" }], "pressures": [{ "id": "press-ghost", "toward": "eased" }] } }));
    assert_eq!(reasons(&applied), ["unknown_id", "unknown_id"]);
    assert_eq!((after["affect"]["needs"].clone(), after["agencyPressure"]["pressures"].clone()), (state["affect"]["needs"].clone(), state["agencyPressure"]["pressures"].clone()));
}

/// Needs and pressures move by `DRIVE_STEP`; met and eased cool them, and a week of cooling resolves them.
#[test]
fn t_p2_drives_move_and_cool() {
    let state = state();
    let (up, _) = run(&state, json!({ "drives": { "needs": [{ "id": "need-an-audience", "toward": "up" }] } }));
    assert!((up["affect"]["needs"][0]["intensity"].as_f64().unwrap() - 0.72).abs() < 1e-9);
    let (met, _) = run(&state, json!({ "drives": { "needs": [{ "id": "need-an-audience", "toward": "met" }] } }));
    assert_eq!(met["affect"]["needs"][0]["status"], "cooling");
    let (resolved, _) = apply(&met, &Deltas::default(), &heard(), "w2", now() + Duration::days(7));
    assert_eq!(resolved["affect"]["needs"][0]["status"], "resolved");
    valid(&resolved);
}

/// T-P2: a publicName change yields one identity diff; with no review room no identity is changed.
#[test]
fn t_p2_identity_diff() {
    let (after, applied) = run(&state(), json!({ "self": { "identity": { "publicName": "Tobiah of the River" } } }));
    assert_eq!(applied.identity, vec![IdentityDiff { field: "publicName".into(), before: json!("Tobiah Fenn"), after: json!("Tobiah of the River") }]);
    assert_eq!(after["publicName"], "Tobiah of the River");
    valid(&after);
    let (same, applied) = run(&state(), json!({ "self": { "identity": { "publicName": "Tobiah Fenn" } } }));
    assert_eq!((applied.identity.len(), same["publicName"].clone()), (0, json!("Tobiah Fenn")), "no change, no diff");
    let hidden = Heard { identity_visible: false, ..heard() };
    let (after, applied) = apply(&state(), &deltas(json!({ "self": { "identity": { "publicName": "Someone Else", "values": [{ "label": "Quiet", "summary": "Tobiah keeps quiet." }] } } })), &hidden, "w1", now());
    assert_eq!((reasons(&applied), applied.identity.len(), after["publicName"].clone(), after["values"].clone()), (vec!["no_review_room".to_owned()], 0, state()["publicName"].clone(), state()["values"].clone()));
}

/// One stance or value change a wake, across both.
#[test]
fn t_p2_one_self_change_a_wake() {
    let (after, applied) = run(&state(), json!({ "self": { "stances": [{ "id": "stance-slow-is-kind", "principle": "Slow is kind.", "summary": "Tobiah answers slowly so people can finish." }], "identity": { "values": [{ "label": "Patience", "summary": "Tobiah waits for people." }] } } }));
    assert_eq!(reasons(&applied), ["over_bound"]);
    assert_eq!(after["affect"]["doctrineStances"][0]["summary"], "Tobiah answers slowly so people can finish.");
    assert_eq!(after["values"], state()["values"]);
    let (after, applied) = run(&state(), json!({ "self": { "identity": { "values": [{ "label": "Patience", "summary": "Tobiah waits for people.", "priority": 0.7 }] } } }));
    assert_eq!((applied.identity.len(), after["values"].as_array().unwrap().len()), (1, state()["values"].as_array().unwrap().len() + 1));
    valid(&after);
}

/// T-P2: an intention added with expires_in_hours 2 reads readiness expired and status retired after 2 h.
#[test]
fn t_p2_intention_expires() {
    let (after, applied) = run(&state(), json!({ "intend": { "add": [{ "summary": "Tobiah means to ask Deru about the crossword.", "expires_in_hours": 2, "readiness": "later", "urgency": 0.4 }] } }));
    let action = &after["candidateActions"]["actions"][0];
    assert_eq!((action["status"].as_str(), action["readiness"].as_str(), action["customActionType"].as_str(), action["riskLevel"].as_str()), (Some("active"), Some("waiting"), Some("intention"), Some("low")));
    assert_eq!(applied.changes.len(), 1);
    valid(&after);
    let (later, _) = apply(&after, &Deltas::default(), &heard(), "w2", now() + Duration::hours(2) + Duration::minutes(1));
    let action = &later["candidateActions"]["actions"][0];
    assert_eq!((action["status"].as_str(), action["readiness"].as_str()), (Some("retired"), Some("expired")));
    valid(&later);
    // A week later it is removed.
    let (gone, applied) = apply(&later, &Deltas::default(), &heard(), "w3", now() + Duration::days(8));
    assert_eq!((gone["candidateActions"]["actions"].as_array().unwrap().len(), applied.pruned), (0, 1));
}

/// At most three intentions a wake, each within a week and a kept text; ready and drop touch only intentions.
#[test]
fn t_p2_intentions_are_bounded() {
    let add = |text: &str, hours: i64| json!({ "summary": text, "expires_in_hours": hours });
    let (after, applied) = run(&state(), json!({ "intend": { "add": [add("Tobiah means to write the welcome.", 24), add("Tobiah means to read the saga.", 169), add("", 10), add("Tobiah means to rest.", 48), add("Tobiah means to visit Kiko.", 72), add("Tobiah means to water the plants.", 72)] } }));
    assert_eq!((after["candidateActions"]["actions"].as_array().unwrap().len(), reasons(&applied)), (3, vec!["bad_expiry".to_owned(), "empty".to_owned(), "over_bound".to_owned()]));
    let id = after["candidateActions"]["actions"][0]["id"].as_str().unwrap().to_owned();
    let (after, _) = run(&after, json!({ "intend": { "ready": [id.clone()], "drop": [after["candidateActions"]["actions"][1]["id"]] } }));
    assert_eq!((after["candidateActions"]["actions"][0]["readiness"].as_str(), after["candidateActions"]["actions"][1]["status"].as_str()), (Some("ready"), Some("retired")));
    // Something Self put there that is no intention is left alone.
    let mut other = state();
    other["candidateActions"]["actions"] = json!([{ "id": "ca-1", "status": "active", "actionType": "speak", "readiness": "ready", "riskLevel": "low", "target": { "kind": "self", "id": "eureka" }, "summary": "Say hello.", "createdAt": "2026-11-19T10:00:00Z", "updatedAt": "2026-11-19T10:00:00Z", "expiresAt": "2026-11-19T11:00:00Z" }]);
    let (after, applied) = run(&other, json!({ "intend": { "drop": ["ca-1"] } }));
    assert_eq!((after["candidateActions"].clone(), reasons(&applied)), (other["candidateActions"].clone(), vec!["unknown_id".to_owned()]));
}

/// T-P2: no delta family writes standing tendencies: a kitchen sink of every family leaves them byte-equal.
#[test]
fn t_p2_no_bias_writes() {
    let mut state = state();
    state["affect"]["socialBiases"] = json!([{ "name": "defers to the operator", "value": 0.6, "summary": "Tobiah defers.", "behavioralPull": "yields", "updatedAt": "2026-11-19T10:00:00Z" }]);
    let (after, applied) = run(&state, json!({
        "notes": { "remember": [{ "text": "Tobiah promised Meta a story.", "about": [META], "importance": 0.7 }], "wonder": [{ "text": "Does the heron remember the river?" }] },
        "people": { "bonds": [{ "person": "deru", "trust": "up", "closeness": "up", "summary": "Deru is steady.", "why": "Deru stayed." }], "reads": [{ "person": "kiko", "kind": "mood", "summary": "Kiko seems tired.", "confidence": 0.6 }] },
        "feeling": { "feelings": [{ "name": "warmth", "strength": 0.6, "about": "deru" }], "mood": { "valence": "up" } },
        "drives": { "needs": [{ "id": "need-an-audience", "toward": "down" }] },
        "self": { "stances": [{ "principle": "Stories carry people.", "summary": "Tobiah tells stories to carry people." }], "identity": { "publicDescription": "A slow river-minded storyteller." } },
        "intend": { "add": [{ "summary": "Tobiah means to tell Deru the heron story.", "expires_in_hours": 24 }] }
    }));
    assert_eq!(after["affect"]["socialBiases"], state["affect"]["socialBiases"]);
    assert!(applied.refused.is_empty(), "{:?}", applied.refused);
    valid(&after);
    // The module's own text names none of the fields no wake writes.
    let source = include_str!("../commit.rs");
    for field in ["socialBiases", "voidbotProjection", "embodiment", "privateNotes"] {
        assert!(!source.contains(field), "{field}");
    }
}

/// A bond's summary changes only with a why; the old words go to `lastEvidence`; a bond with someone new starts at 0.5, 0.1, 0.2.
#[test]
fn t_p2_bond_summary_needs_a_why_and_a_new_bond_starts_low() {
    let (after, applied) = run(&state(), json!({ "people": { "bonds": [{ "person": "deru", "summary": "Deru has gone quiet." }] } }));
    assert_eq!(reasons(&applied), ["unexplained"]);
    assert_eq!(bond(&after, DERU)["summary"], bond(&state(), DERU)["summary"]);
    let (after, _) = run(&state(), json!({ "people": { "bonds": [{ "person": "deru", "summary": "Deru has gone quiet lately.", "why": "Deru answered once in three days." }] } }));
    let deru = bond(&after, DERU);
    assert_eq!((deru["summary"].as_str(), deru["lastEvidence"]["summary"].clone()), (Some("Deru has gone quiet lately."), bond(&state(), DERU)["summary"].clone()));
    valid(&after);
    let mut named = heard();
    named.people.push("@ann:gamecult.org".into());
    let (after, applied) = apply(&state(), &deltas(json!({ "people": { "bonds": [{ "person": "@ann:gamecult.org", "kind": "friend", "summary": "Ann asks careful questions.", "why": "Ann asked three." }, { "person": "@ghost:gamecult.org", "trust": "up" }] } })), &named, "w1", now());
    let ann = bond(&after, "@ann:gamecult.org");
    assert_eq!((ann["trust"].as_f64(), ann["tension"].as_f64(), ann["intensity"].as_f64(), ann["relationshipKind"].as_str()), (Some(0.5), Some(0.1), Some(0.2), Some("friend")));
    assert_eq!(reasons(&applied), ["unknown_person"]);
    valid(&after);
}

/// Reads are upserted by person and kind, cool after three days and retire after ten.
#[test]
fn t_p2_reads_upsert_and_age() {
    let (once, _) = run(&state(), json!({ "people": { "reads": [{ "person": "kiko", "kind": "mood", "summary": "Kiko seems tired.", "confidence": 0.6 }] } }));
    let (twice, _) = run(&once, json!({ "people": { "reads": [{ "person": "kiko", "kind": "mood", "summary": "Kiko seems rested.", "confidence": 0.8 }, { "person": "kiko", "kind": "bogus", "summary": "x" }] } }));
    assert_eq!((twice["affect"]["statusReads"].as_array().unwrap().len(), twice["affect"]["statusReads"][0]["summary"].as_str()), (1, Some("Kiko seems rested.")));
    let cooled = apply(&twice, &Deltas::default(), &heard(), "w2", now() + Duration::days(3)).0;
    let retired = apply(&twice, &Deltas::default(), &heard(), "w3", now() + Duration::days(10)).0;
    assert_eq!((cooled["affect"]["statusReads"][0]["status"].as_str(), retired["affect"]["statusReads"][0]["status"].as_str()), (Some("cooling"), Some("retired")));
    valid(&twice);
}

/// Mood moves by its own plasticity; a trait left alone drifts toward its mean, never past it.
#[test]
fn t_p2_mood_by_plasticity_and_drift() {
    let state = state();
    let (after, _) = run(&state, json!({ "feeling": { "mood": { "valence": "down", "arousal": "up" } } }));
    let sit = &after["activationProfile"]["situationalState"];
    assert!((sit["valence"]["currentActivation"].as_f64().unwrap() - (0.7 - 0.3 * 0.25)).abs() < 1e-9);
    assert!((sit["arousal"]["currentActivation"].as_f64().unwrap() - (0.2 + 0.3 * 0.25)).abs() < 1e-9);
    // Dominance was not moved: it sits at its mean already.
    assert_eq!(sit["dominance"]["currentActivation"].as_f64(), Some(0.4));
    let mut away = state.clone();
    away["activationProfile"]["situationalState"]["valence"]["currentActivation"] = json!(0.2);
    away["activationProfile"]["situationalState"]["arousal"]["currentActivation"] = json!(0.26);
    let (drifted, _) = run(&away, json!({}));
    let sit = &drifted["activationProfile"]["situationalState"];
    assert!((sit["valence"]["currentActivation"].as_f64().unwrap() - 0.23).abs() < 1e-9);
    assert_eq!(sit["arousal"]["currentActivation"].as_f64(), Some(0.25), "never past the mean");
    valid(&drifted);
}

/// Notes: at most four kept, two settled; a settle into memory moves a note to `memories` crystallized.
#[test]
fn t_p2_notes_are_bounded_and_settle() {
    let notes: Vec<Value> = (1..=5).map(|n| json!({ "text": format!("Tobiah noted thing number {n}.") })).collect();
    let (after, applied) = run(&state(), json!({ "notes": { "remember": notes } }));
    assert_eq!((after["thoughtMemory"]["shortTerm"].as_array().unwrap().len(), reasons(&applied)), (4, vec!["over_bound".to_owned()]));
    let entry = &after["thoughtMemory"]["shortTerm"][0];
    assert_eq!((entry["target"].clone(), entry["tags"].clone()), (json!({ "kind": "room", "id": MINDS }), json!([format!("room:{MINDS}")])));
    let ids: Vec<String> = after["thoughtMemory"]["shortTerm"].as_array().unwrap().iter().map(|note| note["id"].as_str().unwrap().to_owned()).collect();
    let (settled, applied) = run(&after, json!({ "notes": { "settle": [{ "id": ids[0], "into": "memory" }, { "id": ids[1], "into": "resolved" }, { "id": ids[2], "into": "resolved" }, { "id": "nope", "into": "resolved" }] } }));
    assert_eq!(reasons(&applied), ["over_bound", "over_bound"]);
    assert_eq!((settled["thoughtMemory"]["shortTerm"].as_array().unwrap().len(), settled["thoughtMemory"]["memories"].as_array().unwrap().len() - state()["thoughtMemory"]["memories"].as_array().unwrap().len()), (3, 1));
    let memory = settled["thoughtMemory"]["memories"].as_array().unwrap().iter().find(|memory| memory["id"] == ids[0].as_str()).unwrap();
    assert_eq!(memory["status"], "crystallized");
    valid(&settled);
    // A private note made in a direct message keeps that room's tag.
    let dm = Heard { room: Some("!dm-aqua:gamecult.org".into()), ..heard() };
    let (after, _) = apply(&state(), &deltas(json!({ "notes": { "remember": [{ "text": "Aqua told Tobiah privately she is tired.", "private": true }] } })), &dm, "w1", now());
    assert_eq!(after["thoughtMemory"]["shortTerm"][0]["tags"], json!(["room:!dm-aqua:gamecult.org", "private"]));
}

/// A resolved note older than a week is removed, and one resolved with no time is stamped.
#[test]
fn t_p2_resolved_notes_are_pruned() {
    let mut state = state();
    state["thoughtMemory"]["shortTerm"] = json!([
        { "id": "st-old", "status": "resolved", "target": { "kind": "self", "id": "eureka" }, "summary": "Old.", "tension": "", "actionImplication": "", "createdAt": "2026-11-01T10:00:00Z", "updatedAt": "2026-11-01T10:00:00Z" },
        { "id": "st-new", "status": "resolved", "target": { "kind": "self", "id": "eureka" }, "summary": "Untimed.", "tension": "", "actionImplication": "", "createdAt": "2026-11-01T10:00:00Z", "updatedAt": "not a time" }
    ]);
    let (after, applied) = run(&state, json!({}));
    assert_eq!((after["thoughtMemory"]["shortTerm"].as_array().unwrap().len(), applied.pruned, after["thoughtMemory"]["shortTerm"][0]["updatedAt"].clone()), (1, 1, json!(now().to_rfc3339())));
}

/// Soul s1: the bounds are per wake per target, never per entry. Three entries for one person move trust once, two for one need
/// move it once, and a feeling named three times rises once.
#[test]
fn t_p2_duplicate_entries_move_a_target_once() {
    let state = state();
    let start = bond(&state, "kiko")["trust"].as_f64().unwrap();
    let (after, _) = run(&state, json!({ "people": { "bonds": [{ "person": "kiko", "trust": "up" }, { "person": "kiko", "trust": "up" }, { "person": "kiko", "trust": "up" }] } }));
    assert!((bond(&after, "kiko")["trust"].as_f64().unwrap() - (start + BOND_STEP).min(1.0)).abs() < 1e-9, "three ups are one step");
    let (cancelled, _) = run(&state, json!({ "people": { "bonds": [{ "person": "kiko", "trust": "up" }, { "person": "kiko", "trust": "down" }] } }));
    assert!((bond(&cancelled, "kiko")["trust"].as_f64().unwrap() - start).abs() < 1e-9, "up and down cancel");
    let before = state["affect"]["needs"][0]["intensity"].as_f64().unwrap();
    let (after, _) = run(&state, json!({ "drives": { "needs": [{ "id": "need-an-audience", "toward": "up" }, { "id": "need-an-audience", "toward": "up" }] } }));
    assert!((after["affect"]["needs"][0]["intensity"].as_f64().unwrap() - (before + DRIVE_STEP)).abs() < 1e-9, "two ups are one step");
    let (after, _) = run(&state, json!({ "feeling": { "feelings": [{ "name": "anger", "strength": 0.9 }, { "name": "Anger", "strength": 0.9 }, { "name": "anger", "strength": 0.8 }] } }));
    assert_eq!((after["affect"]["moodDimensions"].as_array().unwrap().len(), after["affect"]["moodDimensions"][0]["value"].as_f64()), (1, Some(0.35)));
    valid(&after);
}

/// A bond made this wake is not moved this wake, whatever else the entries say.
#[test]
fn t_p2_a_bond_made_is_not_moved() {
    let mut named = heard();
    named.people.push("@ann:gamecult.org".into());
    let made = json!({ "person": "@ann:gamecult.org", "summary": "Ann asks careful questions.", "why": "Ann asked three." });
    let (after, applied) = apply(&state(), &deltas(json!({ "people": { "bonds": [made, { "person": "@ann:gamecult.org", "trust": "up", "tension": "up", "closeness": "up" }] } })), &named, "w1", now());
    let ann = bond(&after, "@ann:gamecult.org");
    assert_eq!((ann["trust"].as_f64(), ann["tension"].as_f64(), ann["intensity"].as_f64()), (Some(0.5), Some(0.1), Some(0.2)));
    assert_eq!(applied.changes.iter().filter(|change| change["family"] == "people").count(), 1);
}

/// I16.7 on every kept label: an intention's target, a feeling's name, a note's about and its tag carry no run of heard words, and a
/// feeling's name is short.
#[test]
fn t_p2_labels_refuse_what_was_heard() {
    let line = "tell Deru about the forty eight hour passkey cooling off period before friday";
    let said = "tell Deru about the forty eight hour passkey cooling off";
    let heard = Heard { lines: vec![line.into()], ..heard() };
    let go = |value: Value| apply(&state(), &deltas(value), &heard, "w1", now());
    let (after, applied) = go(json!({ "intend": { "add": [{ "summary": "Tobiah means to ask Deru something.", "target": said, "expires_in_hours": 5 }] } }));
    assert_eq!((reasons(&applied), after["candidateActions"]["actions"].clone()), (vec!["echo".to_owned()], state()["candidateActions"]["actions"].clone()));
    let (_, applied) = go(json!({ "feeling": { "feelings": [{ "name": said, "strength": 0.5 }] } }));
    assert_eq!(reasons(&applied), ["long"], "a name is a short label");
    let (_, applied) = go(json!({ "feeling": { "feelings": [{ "name": "a b c d e f g h", "strength": 0.5 }] } }));
    assert_eq!(reasons(&applied), Vec::<String>::new(), "short labels pass");
    let (after, applied) = go(json!({ "notes": { "remember": [{ "text": "Deru owes Tobiah an answer.", "about": [said] }], "wonder": [{ "text": "Will Deru answer soon?", "about": [said] }] } }));
    assert_eq!((reasons(&applied), after["thoughtMemory"]["shortTerm"].clone()), (vec!["echo".to_owned(), "echo".to_owned()], state()["thoughtMemory"]["shortTerm"].clone()));
}

/// One stance or value change a wake: a second stance is over the bound, and the first stands.
#[test]
fn t_p2_two_stances_are_one_change() {
    let stances = json!([{ "id": "stance-slow-is-kind", "principle": "Slow is kind.", "summary": "Tobiah answers slowly." }, { "principle": "Plain words.", "summary": "Tobiah keeps his words plain." }]);
    let (after, applied) = run(&state(), json!({ "self": { "stances": stances } }));
    assert_eq!(reasons(&applied), ["over_bound"]);
    assert_eq!(after["affect"]["doctrineStances"].as_array().unwrap().len(), state()["affect"]["doctrineStances"].as_array().unwrap().len());
    assert_eq!(after["affect"]["doctrineStances"][0]["summary"], "Tobiah answers slowly.");
}

/// An intention whose words equal an open one's, up to case and spacing, is not added; a rewording is the model's to catch, a
/// dropped one may be meant again, and a drop by id retires only the intention it names.
#[test]
fn an_intention_open_in_the_same_words_is_not_added_again() {
    let open = |state: &Value| state["candidateActions"]["actions"].as_array().unwrap().iter().filter(|action| action["status"] == "active").count();
    let add = |text: &str| json!({ "intend": { "add": [{ "summary": text, "expires_in_hours": 24 }] } });
    let (first, _) = run(&state(), add("Tobiah means to list the directory above the Aetheria path."));
    let id = first["candidateActions"]["actions"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap().to_owned();
    let (again, applied) = run(&first, add("  tobiah means to LIST the directory\tabove the aetheria path. "));
    assert_eq!((open(&again), reasons(&applied)), (open(&first), vec!["duplicate".to_owned()]));
    let (twice, applied) = run(&first, json!({ "intend": { "add": [
        { "summary": "Tobiah means to list a different directory.", "expires_in_hours": 24 },
        { "summary": "Tobiah means to list a different DIRECTORY.", "expires_in_hours": 24 },
    ] } }));
    assert_eq!((open(&twice), reasons(&applied)), (open(&first) + 1, vec!["duplicate".to_owned()]), "one batch cannot hold the same words twice");
    let (dropped, _) = run(&first, json!({ "intend": { "drop": [id.clone()] } }));
    assert_eq!(open(&dropped), open(&first) - 1);
    let (meant_again, applied) = run(&dropped, add("Tobiah means to list the directory above the Aetheria path."));
    assert_eq!((open(&meant_again), reasons(&applied)), (open(&dropped) + 1, vec![]));
}

/// A batch's own drops come first, so dropping an intention and adding it again in the same words retires the old one and opens a
/// fresh one; and an add in an open waiting intention's words, marked ready, makes that one ready rather than being refused.
#[test]
fn a_drop_frees_its_words_and_a_ready_re_add_readies_the_open_intention() {
    let intentions = |state: &Value| state["candidateActions"]["actions"].as_array().unwrap().iter().filter(|action| action["customActionType"] == "intention").cloned().collect::<Vec<_>>();
    let words = "Tobiah means to list the directory above the Aetheria path.";
    let (first, _) = run(&state(), json!({ "intend": { "add": [{ "summary": words, "expires_in_hours": 24 }] } }));
    let old = intentions(&first).last().unwrap().clone();
    let (swapped, applied) = run(&first, json!({ "intend": { "drop": [old["id"]], "add": [{ "summary": words, "expires_in_hours": 24 }] } }));
    let after = intentions(&swapped);
    // (Both wakes here share one key, so the fresh intention's id repeats the old one's: told apart by status.)
    let states = after.iter().filter(|action| action["summary"] == words).map(|action| action["status"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!((states, reasons(&applied)), (vec!["retired".to_owned(), "active".to_owned()], vec![]));

    assert_eq!(old["readiness"], "waiting");
    let (readied, applied) = run(&first, json!({ "intend": { "add": [{ "summary": words.to_uppercase(), "expires_in_hours": 24, "readiness": "ready" }] } }));
    let after = intentions(&readied);
    assert_eq!((after.len(), after.last().unwrap()["id"].clone(), after.last().unwrap()["readiness"].as_str(), reasons(&applied)), (intentions(&first).len(), old["id"].clone(), Some("ready"), vec![]));
    let (still, applied) = run(&first, json!({ "intend": { "add": [{ "summary": words, "expires_in_hours": 24, "readiness": "later" }] } }));
    assert_eq!((intentions(&still).last().unwrap()["readiness"].as_str(), reasons(&applied)), (Some("waiting"), vec!["duplicate".to_owned()]), "only a ready add readies");
}
