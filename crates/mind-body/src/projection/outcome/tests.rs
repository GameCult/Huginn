use serde_json::{Value, json};

use super::*;
use crate::projection::interpret::tests::{amendable_packet, answered, packet};

const MINDS: &str = "#minds:gamecult.org";

/// Heimdall's record of a turn whose Interpreter answered `answer` over `prose`, with the room's receipts for `posted`.
fn record(prose: &str, answer: Value, posted: &[&str]) -> Value {
    let decision = answered(&packet(), prose, answer);
    let posted: Vec<Value> = posted.iter().enumerate().map(|(at, text)| json!({ "event": format!("{}", 40 + at), "room": MINDS, "text": text })).collect();
    json!({ "interpreter": decision, "posted": posted })
}

/// What Heimdall (he/him) is told of `record`, and what is omitted.
fn told(record: &Value) -> (Vec<String>, Vec<String>) {
    let outcome = outcome_of(record).expect("a record");
    (outcome.lines(packet().forms), outcome.omitted)
}

#[test]
fn a_line_that_went_out_is_told_verbatim_where_it_went() {
    let (lines, omitted) = told(&record("I nod. <typed>Hi Nibu.\n\nGood tag.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &["Hi Nibu.\n\nGood tag."]));
    assert_eq!(lines, ["- He said in #minds:gamecult.org: \"Hi Nibu.\\n\\nGood tag.\""], "escaped as every packet line is");
    assert!(omitted.is_empty(), "{omitted:?}");
}

#[test]
fn a_refused_echo_and_a_line_past_the_turns_lines_are_told_with_her_draft() {
    let (echo, _) = told(&record("<typed>The economy is still the least-built part!</typed> I say it back.", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &[]));
    assert_eq!(echo, ["- These were mostly the words he had just heard, so they did not go out as his own. He wrote: \"The economy is still the least-built part!\""]);
    let (over, _) = told(&record("<typed>One.</typed> <typed>Two.</typed> <typed>Three.</typed>", json!({ "say": [{ "draft": 1 }, { "draft": 2 }, { "draft": 3 }], "gaps": [] }), &["One.", "Two."]));
    assert_eq!(over[2], "- He had already said enough that turn; this did not go out. He wrote: \"Three.\"", "{over:?}");
}

#[test]
fn a_gap_is_told_by_its_kind_with_a_draft_as_written_and_a_thought_as_thought() {
    let prose = "If Kiko asks again: <typed>Fine, you win.</typed> I want to see the shape of that sound. I'll tell Meta I'm fine, more or less.";
    let gaps = json!([
        { "kind": "conditional", "draft": 1, "quote": null, "detail": "only if asked" },
        { "kind": "missing_affordance", "draft": null, "quote": "I want to see the shape of that sound.", "detail": "MODEL-DETAIL he has no spectrogram" },
        { "kind": "unwritten", "draft": null, "quote": "I'll tell Meta I'm fine, more or less.", "detail": "" },
        { "kind": "elsewhere", "draft": null, "quote": "tell", "detail": "" },
    ]);
    let (lines, omitted) = told(&record(prose, json!({ "say": [], "gaps": gaps }), &[]));
    assert_eq!(
        lines,
        [
            "- He wrote words for #minds:gamecult.org and did not say them. He wrote: \"Fine, you win.\"",
            "- He reached for this; there is no way to do it from a chat turn yet; it is recorded as a request. In his thought: \"I want to see the shape of that sound.\"",
            "- He meant to say something and did not write the words he would type, so nothing went out. In his thought: \"I'll tell Meta I'm fine, more or less.\"",
        ]
    );
    assert!(lines.iter().all(|line| !line.contains("MODEL-DETAIL")), "the model's detail is never what he is told");
    assert_eq!(omitted.len(), 1, "the unlocated gap is omitted and reported: {omitted:?}");
    assert!(omitted[0].contains("\"tell\""), "{omitted:?}");
}

#[test]
fn an_unfinished_draft_and_a_failed_turn_are_told_as_what_they_were() {
    let (lines, _) = told(&record("<typed>I was about to tell you that", json!({ "say": [], "gaps": [] }), &[]));
    assert_eq!(lines, ["- The turn ended before he finished writing it; it did not go out. He wrote: \"I was about to tell you that\""]);
    let failed = "- Nothing came of his last moment: it broke off before anything happened, not by his choice.";
    assert_eq!(told(&json!({ "failed": "the provider failed the call: Overloaded" })).0, [failed]);
    assert_eq!(told(&json!({ "interpreter": { "failed": "the answer is not the speech contract" }, "posted": [] })).0, [failed]);
}

#[test]
fn a_chosen_silence_tells_her_nothing_and_no_record_is_no_outcome() {
    let silent = outcome_of(&record("The quiet is fine. I let it be.", json!({ "say": [], "gaps": [] }), &[])).unwrap();
    assert_eq!((silent.len(), silent.omitted.len()), (0, 0));
    assert_eq!(outcome_of(&Value::Null), None);
}

#[test]
fn a_line_said_with_no_receipt_is_not_told_as_said() {
    let (lines, omitted) = told(&record("<typed>Hi.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &[]));
    assert!(lines.is_empty(), "nothing says it went out: {lines:?}");
    assert!(omitted[0].contains("no receipt"), "{omitted:?}");
}

#[test]
fn the_table_speaks_of_her_in_her_own_pronouns() {
    let outcome = outcome_of(&record("<typed>Hi.</typed> <typed>There.</typed> <typed>Again.</typed>", json!({ "say": [{ "draft": 1 }, { "draft": 2 }, { "draft": 3 }], "gaps": [] }), &["Hi.", "There."])).unwrap();
    for (pronouns, line) in [("she/her", "- She had already said enough that turn"), ("any", "- They had already said enough that turn")] {
        let her = crate::projection::select::forms(&json!({ "presentation": { "pronouns": pronouns } }));
        assert!(outcome.lines(her)[2].starts_with(line), "{pronouns}: {:?}", outcome.lines(her));
    }
}

#[test]
fn no_other_source_builds_her_outcome_and_this_one_writes_nothing() {
    let own = include_str!("../outcome.rs");
    for write in ["PersonaPut", "persona_put", "Admit", "admit("] {
        assert!(!own.contains(write), "outcome.rs reaches a write: {write}");
    }
    for (name, source) in [
        ("select.rs", include_str!("../select.rs")),
        ("narrate.rs", include_str!("../narrate.rs")),
        ("interpret.rs", include_str!("../interpret.rs")),
        ("simulate.rs", include_str!("../simulate.rs")),
        ("harness.rs", include_str!("../harness.rs")),
        ("projection.rs", include_str!("../../projection.rs")),
    ] {
        for told in ["recorded as a request", "broke off before anything happened", "did not go out"] {
            assert!(!source.contains(told), "{name} builds outcome text: {told}");
        }
    }
}

/// Heimdall's record of an amendment of `a1` (or `target`) by his draft, with the actuator's `edited` receipts.
fn amended(target: &str, edited: Value) -> Value {
    let decision = answered(&amendable_packet(), "I should fix that. <typed>Couldn't send it after all.</typed>", json!({ "say": [], "gaps": [], "amend": [{ "target": target, "draft": 1 }] }));
    json!({ "interpreter": decision, "posted": [], "edited": edited })
}

#[test]
fn an_amendment_is_told_by_the_actuators_receipt() {
    let made = told(&amended("a1", json!([{ "event": "$ev-1", "refusal": null }])));
    assert_eq!(made.0, ["- He added to what he said in #minds:gamecult.org: \"Couldn't send it after all.\""]);
    for (refusal, why) in [("not_found", "it is gone."), ("not_hers", "it is not a line of his."), ("too_long", "it would be too long.")] {
        let (lines, _) = told(&amended("a1", json!([{ "event": "$ev-1", "refusal": refusal }])));
        assert_eq!(lines, [format!("- The line he meant to add to could not be changed: {why} He wrote: \"Couldn't send it after all.\"")]);
    }
    let (lines, omitted) = told(&amended("a1", json!([])));
    assert!(lines.is_empty() && omitted[0].contains("no receipt"), "an amendment nothing says was made is not told as made: {lines:?} {omitted:?}");
    let (off, _) = told(&amended("zz", json!([])));
    assert_eq!(off, ["- He meant to add to something he said, and it was not changed. He wrote: \"Couldn't send it after all.\""]);
}

#[test]
fn a_note_to_self_is_told_as_left_and_never_as_read() {
    let note = |suggest: Value| record("<typed>The kettle wants a softer attack.</typed> <typed>And the door.</typed>", json!({ "say": [], "gaps": [], "suggest": suggest }), &[]);
    let (left, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }])));
    assert_eq!(left, ["- He left a note for Self: \"The kettle wants a softer attack.\". It is in Self's inbox, for when Self next reads it."]);
    let (private, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": true }])));
    assert_eq!(private, ["- He meant to leave Self a note, and it was not left: it carried something he may not pass on. He wrote: \"The kettle wants a softer attack.\""]);
    let (second, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }, { "kind": "idea", "draft": 2, "about": null, "private": false }])));
    assert!(second.contains(&"- He had already left Self a note that turn. He wrote: \"And the door.\"".to_owned()) && second.len() == 2, "{second:?}");
    assert!(left.iter().chain(&private).chain(&second).all(|line| !line.contains(" read it") || line.contains("next reads it")), "read is never claimed");
}

#[test]
fn soul_someone_elses_words_in_his_thought_are_shown_as_his_thought_never_as_his_words() {
    let prose = "Meta said, \"Nobody touches the release branch tonight.\" I keep turning that over.";
    let (lines, _) = told(&record(prose, json!({ "say": [], "gaps": [{ "kind": "unwritten", "draft": null, "quote": "Nobody touches the release branch tonight.", "detail": "" }] }), &[]));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].ends_with("In his thought: \"Nobody touches the release branch tonight.\"") && !lines[0].contains("He wrote"), "{lines:?}");
}

#[test]
fn soul_a_gap_that_contradicts_what_went_out_is_not_told() {
    let (lines, omitted) = told(&record("<typed>Hi Nibu.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [{ "kind": "conditional", "draft": 1, "quote": null, "detail": "" }] }), &["Hi Nibu."]));
    assert_eq!(lines, ["- He said in #minds:gamecult.org: \"Hi Nibu.\""]);
    assert!(omitted.iter().any(|why| why.contains("acted")), "{omitted:?}");
}
