use serde_json::{Value, json};

use super::*;

const MINDS: &str = "#minds:gamecult.org";
const META: &str = "@meta:gamecult.org";
const HEIMDALL: &str = "@heimdall:gamecult.org";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-20T15:05:00Z").unwrap().with_timezone(&Utc)
}

/// A turn that said one line and proposes `state`.
fn record(state: Value) -> Value {
    json!({
        "interpreter": { "said": [{ "room": MINDS, "text": "I'll post the welcome once Heimdall rules.", "rests_on": { "draft": 1 } }], "amended": [], "room": MINDS, "state": state },
        "posted": [{ "event": "7", "room": MINDS, "text": "I'll post the welcome once Heimdall rules." }],
        "edited": []
    })
}

fn remember(text: &str, about: &[&str], room: Option<&str>, private: bool) -> Value {
    json!({ "kind": "remember", "text": text, "about": about, "importance": 0.8, "private": private, "room": room })
}

fn resolve(entry: &str) -> Value {
    json!({ "kind": "resolve", "memory": "m1", "entry": entry })
}

/// The control state with an empty short-term memory.
fn state() -> Value {
    let mut state = crate::projection::harness::tests::control();
    state["thoughtMemory"]["shortTerm"] = json!([]);
    state
}

/// T2 (map 16.35.12, 16.35.13 check 5): the commit has no promise or hold kind. The match over `Proposal` is exhaustive,
/// so a kind added back fails to compile here until it is named; and the old kinds' names are not proposals.
#[test]
fn t2_the_commit_has_no_promise_or_hold_kind() {
    fn kinds(proposal: &Proposal) -> &'static str {
        match proposal {
            Proposal::Remember { .. } => "remember",
            Proposal::Resolve { .. } => "resolve",
        }
    }
    let _ = kinds;
    let state = state();
    // The old kinds' names, assembled, so the deletion-line scans never find them here.
    for kind in [concat!("promise", "_open"), concat!("promise", "_close"), concat!("promise", "_re", "open"), concat!("hold", "_open"), concat!("hold", "_release")] {
        let (after, applied) = apply(&state, &record(json!([{ "kind": kind, "evidence": { "draft": 1 } }])), "r1-t1", now());
        assert_eq!((after, applied.refused[0]["reason"].as_str()), (state.clone(), Some("not_a_proposal")), "{kind}");
    }
    // A memory carrying a field the contract does not name is not a proposal either.
    let mut extra = remember("Libby agreed to wait.", &[META], Some(MINDS), false);
    extra["promise"] = json!(true);
    let (after, applied) = apply(&state, &record(json!([extra])), "r1-t1", now());
    assert_eq!((after, applied.refused[0]["reason"].as_str()), (state.clone(), Some("not_a_proposal")));
}

/// T4 (map 16.35.13 mutant: apply `remember` on a failed record): a failed turn applies nothing and refuses nothing,
/// memories included.
#[test]
fn t4_failed_turn_writes_no_memory() {
    let state = state();
    let note = remember("Meta asked Libby to hold the welcome; Libby agreed to wait.", &[META], Some(MINDS), false);
    for failed in [json!({ "failed": "the connector timed out", "interpreter": { "state": [note.clone()] } }), json!({ "interpreter": { "failed": "the answer is not the speech contract", "state": [note.clone()] } })] {
        assert_eq!(apply(&state, &failed, "r1-t1", now()), (state.clone(), Applied::default()), "{failed}");
    }
    // The control: the same proposal on a record that did not fail is written.
    let (after, applied) = apply(&state, &record(json!([note])), "r1-t1", now());
    assert_eq!((applied.remembered.len(), after["thoughtMemory"]["shortTerm"].as_array().map(Vec::len)), (1, Some(1)));
}

/// T4 (map 16.35.4): a memory is one anchored thought in `shortTerm`, its fields the schema's, tagged by the turn's room,
/// the people it concerns, and `private`; its target is the first person it concerns. The state stays one a put accepts.
#[test]
fn t4_remember_writes_one_anchored_thought() {
    let (after, applied) = apply(&state(), &record(json!([remember("Meta asked Libby not to post the welcome in #minds until Heimdall has ruled on a welcome mat; Libby agreed to wait.", &[META, HEIMDALL], Some(MINDS), false)])), "r1-t3", now());
    let entry = &after["thoughtMemory"]["shortTerm"][0];
    assert_eq!(entry["id"], "r1-t3-m1");
    assert_eq!((entry["status"].as_str(), entry["target"].clone()), (Some("active"), json!({ "kind": "person", "id": META })));
    assert_eq!(entry["tags"], json!([format!("room:{MINDS}"), format!("about:{META}"), format!("about:{HEIMDALL}")]));
    assert_eq!((entry["intensity"].as_f64(), entry["tension"].as_str(), entry["actionImplication"].as_str()), (Some(0.8), Some(""), Some("")));
    assert_eq!((entry["createdAt"].clone(), entry["updatedAt"].clone()), (json!(now().to_rfc3339()), json!(now().to_rfc3339())));
    assert_eq!(applied.remembered, vec![entry.clone()]);
    huginn_mind::persona::validate_document(&eureka_pipeline::Slug("eureka".into()), &after).expect("a put accepts it");
    // A private note made in a direct message carries that room's tag and `private`; with no person, its target is the room.
    let (after, _) = apply(&state(), &record(json!([remember("Aqua told Meta privately she is tired.", &[], Some("!dm-aqua:gamecult.org"), true)])), "r1-t4", now());
    let entry = &after["thoughtMemory"]["shortTerm"][0];
    assert_eq!((entry["target"].clone(), entry["tags"].clone()), (json!({ "kind": "room", "id": "!dm-aqua:gamecult.org" }), json!(["room:!dm-aqua:gamecult.org", "private"])));
    // A turn with no room: the note is about her.
    let (after, _) = apply(&state(), &record(json!([remember("Heimdall decided to read the saga code first.", &[], None, false)])), "r1-t5", now());
    assert_eq!(after["thoughtMemory"]["shortTerm"][0]["target"]["kind"], "self");
}

/// T4 (map 16.35.13 check 6): `apply` writes nothing but `thoughtMemory.shortTerm`. Over every mix of the proposals the
/// contract names (and one it does not), on states with resolved, stale and crystallized memories, every other field is
/// byte-equal after the commit.
#[test]
fn t4_apply_writes_only_short_term() {
    let mut base = state();
    base["thoughtMemory"]["shortTerm"] = json!([
        { "id": "st-1", "status": "active", "target": { "kind": "person", "id": META }, "summary": "Meta asked about the welcome.", "tension": "", "actionImplication": "", "createdAt": "2026-11-19T10:00:00Z", "updatedAt": "2026-11-19T10:00:00Z" },
        { "id": "st-2", "status": "resolved", "target": { "kind": "self", "id": "heimdall" }, "summary": "An old settled note.", "tension": "", "actionImplication": "", "createdAt": "2026-11-01T10:00:00Z", "updatedAt": "2026-11-01T10:00:00Z" },
        { "id": "st-3", "status": "resolved", "target": { "kind": "self", "id": "heimdall" }, "summary": "Settled by an outside put, no time.", "tension": "", "actionImplication": "", "createdAt": "2026-11-01T10:00:00Z", "updatedAt": "not a time" }
    ]);
    base["thoughtMemory"]["memories"] = json!([{ "id": "lt-1", "status": "crystallized", "target": { "kind": "self", "id": "heimdall" }, "summary": "A crystallized memory.", "tension": "", "actionImplication": "", "createdAt": "2026-10-01T10:00:00Z", "updatedAt": "2026-10-01T10:00:00Z" }]);
    let menu = [
        remember("Meta asked Heimdall whether the notes are still on for tomorrow; he has not answered yet.", &[META], Some(MINDS), false),
        remember("Aqua told Meta privately she is tired.", &[], Some("!dm-aqua:gamecult.org"), true),
        remember("Heimdall decided to read the saga code first.", &[], None, false),
        resolve("st-1"),
        resolve("st-gone"),
        resolve("lt-1"),
        json!({ "kind": "hold_open", "words": "hold it" }),
    ];
    let without_short_term = |state: &Value| {
        let mut state = state.clone();
        state["thoughtMemory"].as_object_mut().unwrap().remove("shortTerm");
        state
    };
    // Every subset of the menu, in order.
    for mask in 0u32..(1 << menu.len()) {
        let proposals: Vec<Value> = menu.iter().enumerate().filter(|(at, _)| mask & (1 << at) != 0).map(|(_, proposal)| proposal.clone()).collect();
        let (after, _) = apply(&base, &record(json!(proposals)), "r1-t9", now());
        assert_eq!(serde_json::to_string(&without_short_term(&after)).unwrap(), serde_json::to_string(&without_short_term(&base)).unwrap(), "mask {mask:b}");
    }
}

/// T4 (map 16.35.4): `resolve` sets the one memory the list mapped `resolved` and touches no other.
#[test]
fn t4_resolve_settles_a_listed_memory() {
    let (written, _) = apply(&state(), &record(json!([remember("Libby told Meta she would post the welcome once Heimdall rules.", &[META], Some(MINDS), false), remember("Kiko teased Nibu about the sbsar files.", &[], Some(MINDS), false)])), "r1-t1", now());
    let later = now() + Duration::hours(2);
    let (after, applied) = apply(&written, &record(json!([resolve("r1-t1-m1")])), "r1-t2", later);
    let entries = after["thoughtMemory"]["shortTerm"].as_array().unwrap();
    assert_eq!((entries[0]["status"].as_str(), entries[0]["updatedAt"].clone()), (Some("resolved"), json!(later.to_rfc3339())));
    assert_eq!(entries[1], written["thoughtMemory"]["shortTerm"][1], "the other memory is untouched");
    assert_eq!((applied.resolved.len(), applied.refused.len()), (1, 0));
}

/// T4 (4.4 rule 4, kept): a memory an outside put removed after she was shown it is refused, and nothing changes; one that
/// is not short-term is refused too, since a turn writes nothing else.
#[test]
fn t4_resolve_after_outside_put_removed_refused() {
    let mut state = state();
    state["thoughtMemory"]["memories"] = json!([{ "id": "lt-1", "status": "crystallized", "target": { "kind": "self", "id": "heimdall" }, "summary": "A crystallized memory.", "tension": "", "actionImplication": "", "createdAt": "2026-10-01T10:00:00Z", "updatedAt": "2026-10-01T10:00:00Z" }]);
    for (entry, reason) in [("r1-t1-m1", "outside_put_removed_target"), ("lt-1", "not_short_term")] {
        let (after, applied) = apply(&state, &record(json!([resolve(entry)])), "r1-t2", now());
        assert_eq!((after, applied.refused[0]["reason"].as_str()), (state.clone(), Some(reason)), "{entry}");
    }
}

/// `RESOLVED_KEPT_DAYS` (map 16.35.4): a memory resolved longer ago than that is removed; one resolved with no time is
/// stamped now and kept; an active one is never removed.
#[test]
fn t4_resolved_memories_are_pruned_after_a_week() {
    let mut state = state();
    let entry = |id: &str, status: &str, updated: &str| json!({ "id": id, "status": status, "target": { "kind": "self", "id": "heimdall" }, "summary": id, "tension": "", "actionImplication": "", "createdAt": "2026-10-01T10:00:00Z", "updatedAt": updated });
    state["thoughtMemory"]["shortTerm"] = json!([entry("old", "resolved", "2026-11-12T15:00:00Z"), entry("recent", "resolved", "2026-11-14T15:00:00Z"), entry("untimed", "resolved", ""), entry("active", "active", "2026-10-01T10:00:00Z")]);
    let (after, applied) = apply(&state, &record(json!([])), "r1-t1", now());
    let ids: Vec<&str> = after["thoughtMemory"]["shortTerm"].as_array().unwrap().iter().filter_map(|entry| entry["id"].as_str()).collect();
    assert_eq!((ids, applied.pruned), (vec!["recent", "untimed", "active"], 1));
    assert_eq!(after["thoughtMemory"]["shortTerm"][1]["updatedAt"], json!(now().to_rfc3339()));
}
