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
    let outcome = outcome_of(record, &crate::projection::select::Names::none()).expect("a record");
    (outcome.lines(packet().forms), outcome.omitted)
}

#[test]
fn a_line_that_went_out_is_told_as_the_room_having_it() {
    let (lines, omitted) = told(&record("I nod. <typed>Hi Nibu.\n\nGood tag.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &["Hi Nibu.\n\nGood tag."]));
    assert_eq!(lines, ["- #minds:gamecult.org has, from him: \"Hi Nibu.\\n\\nGood tag.\"."], "escaped as every packet line is");
    assert!(omitted.is_empty(), "{omitted:?}");
}

#[test]
fn a_refused_echo_quotes_nothing_and_a_line_past_the_turns_lines_is_told_with_his_draft() {
    let (echo, _) = told(&record("<typed>The economy is still the least-built part!</typed> I say it back.", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &[]));
    assert_eq!(echo, ["- Nothing reached #minds:gamecult.org. What he wrote was mostly the words he had just been sent, so none of it was sent."]);
    assert!(!echo[0].contains("economy"), "an echo row shows none of their words (16.20.4)");
    let (over, _) = told(&record("<typed>One.</typed> <typed>Two.</typed> <typed>Three.</typed>", json!({ "say": [{ "draft": 1 }, { "draft": 2 }, { "draft": 3 }], "gaps": [] }), &["One.", "Two."]));
    assert_eq!(over, ["- Nothing of this reached #minds:gamecult.org: he had already sent two lines that turn. He had drafted: \"Three.\".", "- #minds:gamecult.org has, from him: \"One.\".", "- #minds:gamecult.org has, from him: \"Two.\"."], "what did not happen first, then what did");
}

/// K20: a line refused for replying to no line he may reply to is told as what it was, with his words.
#[test]
fn a_line_replying_to_no_listed_line_is_told_with_his_draft() {
    let (lines, omitted) = told(&record("<typed>Passing it on.</typed>", json!({ "say": [{ "draft": 1, "in_reply_to": "q9" }], "gaps": [] }), &[]));
    assert_eq!(lines, ["- Nothing of this reached #minds:gamecult.org: the line he meant to reply to is not one he can reply to here. He had drafted: \"Passing it on.\"."]);
    assert!(omitted.is_empty(), "{omitted:?}");
}

#[test]
fn each_gap_is_told_by_its_kind_with_a_draft_as_written_and_a_thought_as_thought() {
    let prose = "If Kiko asks again: <typed>Fine, you win.</typed> I want to see the shape of that sound. I'll tell Meta I'm fine, more or less.";
    let gaps = json!([
        { "kind": "missing_affordance", "draft": null, "quote": "I want to see the shape of that sound.", "detail": "MODEL-DETAIL he has no spectrogram" },
        { "kind": "unwritten", "draft": null, "quote": "I'll tell Meta I'm fine, more or less.", "detail": "" },
        { "kind": "elsewhere", "draft": null, "quote": "tell", "detail": "" },
    ]);
    let (lines, omitted) = told(&record(prose, json!({ "say": [], "gaps": gaps, "unsent": [{ "draft": 1, "how": "declined", "quote": "If Kiko asks again" }] }), &[]));
    assert_eq!(
        lines,
        [
            "- Nothing happened. He reached for something he has no way to do from here, now or later, and it will not happen by itself. In his thought: \"I want to see the shape of that sound.\". That he wanted it is kept in his record; no one has taken it up.",
            "- Nothing reached #minds:gamecult.org. He meant to say something and wrote no words to send. In his thought: \"I'll tell Meta I'm fine, more or less.\".",
            "- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"If Kiko asks again\". He had drafted: \"Fine, you win.\".",
        ]
    );
    assert!(lines.iter().all(|line| !line.contains("MODEL-DETAIL")), "the model's detail is never what he is told");
    assert_eq!(omitted.len(), 1, "the unlocated gap is omitted and reported: {omitted:?}");
    assert!(omitted[0].contains("\"tell\""), "{omitted:?}");
    let drafted = |kind: &str| told(&record("<typed>Tell her the render is late.</typed>", json!({ "say": [], "gaps": [{ "kind": kind, "draft": 1, "quote": null, "detail": "" }] }), &[])).0;
    assert_eq!(drafted("addressee"), ["- Nothing reached anyone. He meant to send this and it was unclear to whom. He had drafted: \"Tell her the render is late.\"."]);
    assert_eq!(drafted("elsewhere"), ["- Nothing reached anyone. He meant this for another room or another time, and nothing carries it there; it arrives only if he sends it there. He had drafted: \"Tell her the render is late.\"."]);
}

#[test]
fn a_promise_is_told_as_the_room_having_it_and_what_will_not_happen_by_itself() {
    let text = "Missed you too. I'll send the render tonight.";
    let promise = json!({ "interpreter": { "heard": [], "room": MINDS, "said": [{ "room": MINDS, "text": text }], "refused": [], "gaps": [{ "kind": "missing_affordance", "from": "draft", "draft": 1, "words": text }] }, "posted": [{ "event": "40", "room": MINDS, "text": text }] });
    let (lines, omitted) = told(&promise);
    assert_eq!(lines, ["- #minds:gamecult.org has, from him: \"Missed you too. I'll send the render tonight.\". It promises something he has no way to do, now or later, and it will not happen by itself. The line stands as he wrote it; he can add to it."], "told once, as a promise");
    assert!(omitted.is_empty(), "{omitted:?}");
    let unsent = json!({ "interpreter": { "heard": [], "room": MINDS, "said": [], "refused": [], "gaps": [{ "kind": "missing_affordance", "from": "draft", "draft": 1, "words": text }] }, "posted": [] });
    assert_eq!(told(&unsent).0, ["- Nothing happened. He reached for something he has no way to do from here, now or later, and it will not happen by itself. That he wanted it is kept in his record; no one has taken it up. He had drafted: \"Missed you too. I'll send the render tonight.\"."], "no receipt, no promise row");
}

/// Soul's rows at 0cfc386: a promise in a said line whose receipt's words differ, or that has no receipt, was told
/// "Nothing happened" beside the receipt's "has, from him". What reached the room is the receipt's alone (I16.10).
#[test]
fn a_promise_in_a_said_line_with_no_matching_receipt_is_not_told_as_nothing_happening() {
    let text = "I'll send it tonight.";
    let promise = |posted: Value| json!({ "interpreter": { "heard": [], "room": MINDS, "said": [{ "room": MINDS, "text": text }], "refused": [], "gaps": [{ "kind": "missing_affordance", "from": "draft", "draft": 1, "words": text }] }, "posted": posted });
    let (lines, omitted) = told(&promise(json!([{ "event": "40", "room": MINDS, "text": "I'll send it tonight!" }])));
    assert_eq!(lines, ["- #minds:gamecult.org has, from him: \"I'll send it tonight!\"."], "the receipt alone");
    assert!(omitted.len() == 2 && omitted[1].starts_with("a promise in a line said with no receipt"), "{omitted:?}");
    let (lines, omitted) = told(&promise(json!([])));
    assert!(lines.is_empty() && omitted.len() == 2, "{lines:?} {omitted:?}");
}

#[test]
fn an_unfinished_draft_a_failed_turn_and_a_later_break_are_told_as_what_they_were() {
    let (lines, _) = told(&record("<typed>I was about to tell you that", json!({ "say": [], "gaps": [] }), &[]));
    assert_eq!(lines, ["- Nothing of this reached #minds:gamecult.org: the turn ended before he finished writing it. He had drafted: \"I was about to tell you that\"."]);
    let failed = "- Nothing reached the room, and nothing he meant last time happened: the turn broke off, not by his choice.";
    assert_eq!(told(&json!({ "failed": "the provider failed the call: Overloaded" })).0, [failed]);
    assert_eq!(told(&json!({ "interpreter": { "failed": "the answer is not the speech contract" }, "posted": [] })).0, [failed]);
    let mut broke = record("<typed>Hi Nibu.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &["Hi Nibu."]);
    broke["broke_after"] = json!("commit");
    assert_eq!(told(&broke).0, ["- #minds:gamecult.org has, from him: \"Hi Nibu.\".", "- Nothing more reached #minds:gamecult.org: the rest of that turn broke off, not by his choice."], "the receipts, then the rest of that turn broke off (C3c, 16.20.7)");
}

#[test]
fn a_record_that_failed_and_carries_receipts_is_malformed_told_nothing_and_reported() {
    let mut both = record("<typed>Hi Nibu.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &["Hi Nibu."]);
    both["failed"] = json!("the commit broke");
    let (lines, omitted) = told(&both);
    assert!(lines.is_empty(), "{lines:?}");
    assert!(omitted.len() == 1 && omitted[0].contains("malformed"), "{omitted:?}");
}

#[test]
fn a_chosen_silence_tells_him_nothing_and_no_record_is_no_outcome() {
    let silent = outcome_of(&record("The quiet is fine. I let it be.", json!({ "say": [], "gaps": [] }), &[]), &crate::projection::select::Names::none()).unwrap();
    assert_eq!((silent.len(), silent.omitted.len()), (0, 0));
    assert_eq!(outcome_of(&Value::Null, &crate::projection::select::Names::none()), None);
}

#[test]
fn a_line_said_with_no_receipt_is_not_told_as_said() {
    let (lines, omitted) = told(&record("<typed>Hi.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &[]));
    assert!(lines.is_empty(), "nothing says it went out: {lines:?}");
    assert!(omitted[0].contains("no receipt"), "{omitted:?}");
}

#[test]
fn the_table_speaks_of_her_in_her_own_pronouns() {
    let outcome = outcome_of(&record("<typed>Hi.</typed> <typed>There.</typed> <typed>Again.</typed>", json!({ "say": [{ "draft": 1 }, { "draft": 2 }, { "draft": 3 }], "gaps": [] }), &["Hi.", "There."]), &crate::projection::select::Names::none()).unwrap();
    for (pronouns, line) in [("she/her", "she had already sent two lines"), ("any", "they had already sent two lines")] {
        let her = crate::projection::select::forms(&json!({ "presentation": { "pronouns": pronouns } }));
        assert!(outcome.lines(her)[0].contains(line), "{pronouns}: {:?}", outcome.lines(her));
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
        for told in ["will not happen by itself", "so none of it was sent", "now ending with", "has, from "] {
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
    assert_eq!(made.0, ["- #minds:gamecult.org has his line, now ending with: \"Couldn't send it after all.\". The rest of the line is as it was."]);
    for (refusal, why) in [("not_found", "the line is gone."), ("not_hers", "the line is not his."), ("too_long", "the line would be too long.")] {
        let (lines, _) = told(&amended("a1", json!([{ "event": "$ev-1", "refusal": refusal }])));
        assert_eq!(lines, [format!("- Nothing changed in #minds:gamecult.org: {why} He had drafted: \"Couldn't send it after all.\".")]);
    }
    let (lines, omitted) = told(&amended("a1", json!([])));
    assert!(lines.is_empty() && omitted[0].contains("no receipt"), "an amendment nothing says was made is not told as made: {lines:?} {omitted:?}");
    let (off, _) = told(&amended("zz", json!([])));
    assert_eq!(off, ["- Nothing changed, and nothing reached #minds:gamecult.org: the line he meant to add to is not one he can add to here. He had drafted: \"Couldn't send it after all.\"."]);
}

#[test]
fn a_note_to_self_is_told_as_left_and_never_as_read() {
    let prose = "Then I stop for now. <typed>The kettle wants a softer attack.</typed> <typed>And the door.</typed>";
    let note = |suggest: Value| record(prose, crate::projection::interpret::tests::holding_the_rest(json!({ "say": [], "gaps": [], "suggest": suggest }), prose, "Then I stop for now"), &[]);
    let (left, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }])));
    assert_eq!(left, ["- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"Then I stop for now\". He had drafted: \"And the door.\".", "- He left Self a note: \"The kettle wants a softer attack.\". It waits in Self's inbox until Self reads it; nothing tells him when, and nothing in it happens by itself."]);
    let (private, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": true }])));
    assert_eq!(private, ["- No note was left: it carried something he may not pass on.", "- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"Then I stop for now\". He had drafted: \"And the door.\"."]);
    let (second, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }, { "kind": "idea", "draft": 2, "about": null, "private": false }])));
    assert_eq!(second, ["- No second note was left: one a turn.", "- He left Self a note: \"The kettle wants a softer attack.\". It waits in Self's inbox until Self reads it; nothing tells him when, and nothing in it happens by itself."]);
}

#[test]
fn soul_someone_elses_words_in_his_thought_are_shown_as_his_thought_never_as_his_words() {
    let prose = "Meta said, \"Nobody touches the release branch tonight.\" I keep turning that over.";
    let (lines, _) = told(&record(prose, json!({ "say": [], "gaps": [{ "kind": "unwritten", "draft": null, "quote": "Nobody touches the release branch tonight.", "detail": "" }] }), &[]));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].ends_with("In his thought: \"Nobody touches the release branch tonight.\".") && !lines[0].contains("He wrote"), "{lines:?}");
}

#[test]
fn soul_a_gap_that_contradicts_what_went_out_is_not_told() {
    let (lines, omitted) = told(&record("<typed>Hi Nibu.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [{ "kind": "addressee", "draft": 1, "quote": null, "detail": "" }] }), &["Hi Nibu."]));
    assert_eq!(lines, ["- #minds:gamecult.org has, from him: \"Hi Nibu.\"."]);
    assert!(omitted.iter().any(|why| why.contains("acted")), "{omitted:?}");
}

/// Every row of the table (16.20.5), each record with what it was built to show.
fn every_row() -> Vec<Value> {
    let text = "Missed you too. I'll send the render tonight.";
    let mut broke = record("<typed>Hi Nibu.</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &["Hi Nibu."]);
    broke["broke_after"] = json!("commit");
    let prose = "Then I stop for now. <typed>The kettle wants a softer attack.</typed> <typed>And the door.</typed>";
    let note = |suggest: Value| record(prose, crate::projection::interpret::tests::holding_the_rest(json!({ "say": [], "gaps": [], "suggest": suggest }), prose, "Then I stop for now"), &[]);
    vec![
        record("<typed>The economy is still the least-built part!</typed>", json!({ "say": [{ "draft": 1 }], "gaps": [] }), &[]),
        record("<typed>One.</typed> <typed>Two.</typed> <typed>Three.</typed>", json!({ "say": [{ "draft": 1 }, { "draft": 2 }, { "draft": 3 }], "gaps": [] }), &["One.", "Two."]),
        record("<typed>Passing it on.</typed>", json!({ "say": [{ "draft": 1, "in_reply_to": "q9" }], "gaps": [] }), &[]),
        record(
            "If Kiko asks again: <typed>Fine, you win.</typed> <typed>Tell her.</typed> <typed>Later, maybe.</typed> I want to see the shape of that sound. I'll tell Meta I'm fine, more or less. <typed>And then",
            json!({ "say": [], "unsent": [{ "draft": 1, "how": "declined", "quote": "If Kiko asks again" }], "gaps": [
                { "kind": "addressee", "draft": 2, "quote": null, "detail": "" },
                { "kind": "elsewhere", "draft": 3, "quote": null, "detail": "" },
                { "kind": "missing_affordance", "draft": null, "quote": "I want to see the shape of that sound.", "detail": "" },
                { "kind": "unwritten", "draft": null, "quote": "I'll tell Meta I'm fine, more or less.", "detail": "" },
            ] }),
            &[],
        ),
        json!({ "interpreter": { "heard": [], "room": MINDS, "said": [{ "room": MINDS, "text": text }], "refused": [], "gaps": [{ "kind": "missing_affordance", "from": "draft", "draft": 1, "words": text }] }, "posted": [{ "event": "40", "room": MINDS, "text": text }] }),
        amended("a1", json!([{ "event": "$ev-1", "refusal": null }])),
        amended("a1", json!([{ "event": "$ev-1", "refusal": "too_long" }])),
        amended("zz", json!([])),
        note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }, { "kind": "idea", "draft": 2, "about": null, "private": false }])),
        note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": true }])),
        json!({ "failed": "the provider failed the call: Overloaded" }),
        broke,
    ]
}

#[test]
fn i16_10_every_lines_first_clause_is_what_its_receipt_says_reached_the_room() {
    let her = packet().forms;
    let mut rows = 0;
    for record in every_row() {
        let outcome = outcome_of(&record, &crate::projection::select::Names::none()).unwrap();
        for part in &outcome.parts {
            for (form, rendered) in [("told", Form::Told(usize::MAX)), ("event", Form::Event(&[]))] {
                let (reached, rest) = (part.reached(her, rendered), part.rest(her, rendered));
                let line = if form == "told" { part.told(her, usize::MAX) } else { part.event(her, &[]) };
                assert_eq!(line, format!("- {reached}{rest}"), "{form}: {part:?}");
                // "{Room} has" only on a receipt that a line went out or was added to.
                let receipt = matches!(part, Part::Said { .. } | Part::Promise { .. } | Part::Amended { .. });
                assert_eq!(reached.starts_with("#minds:gamecult.org has"), receipt, "{form}: {part:?}: {reached}");
                assert!(receipt || matches!(part, Part::NoteLeft(_)) || reached.starts_with("Nothing") || reached.starts_with("No "), "{form}: {part:?}: {reached}");
                for claim in ["Nothing reached", "reached the room", "reached anyone", " has, from", " has a line", "now ending with", "now added to", "went out"] {
                    assert!(!rest.contains(claim), "{form}: {part:?}: only the first clause says what reached the room: {rest}");
                }
            }
            rows += 1;
        }
    }
    assert!(rows >= 16, "{rows}");
}

#[test]
fn no_row_says_as_her_own_recorded_as_queued_or_landed() {
    for pronouns in ["she/her", "he/him", "any"] {
        let her = crate::projection::select::forms(&json!({ "presentation": { "pronouns": pronouns } }));
        for record in every_row() {
            for line in outcome_of(&record, &crate::projection::select::Names::none()).unwrap().lines(her) {
                for banned in ["as her own", "as his own", "as their own", "recorded as", "queue", "landed"] {
                    assert!(!line.contains(banned), "{pronouns}: {banned} in {line}");
                }
            }
        }
    }
}

/// K43 (map 16.29.10): the decision no longer carries what its turn heard, and nothing she is told depends on it. Her
/// words are told verbatim whatever she was sent: a record that still carries a `heard` holding her own words is told
/// the same as one without it.
#[test]
fn k43_her_words_are_told_verbatim_whatever_the_record_heard() {
    let prose = "<typed>Back at the kettle.</typed> <typed>Fine, you win.</typed> I want to see the shape of that sound.";
    let gaps = json!([{ "kind": "elsewhere", "draft": 2, "quote": null, "detail": "" }, { "kind": "missing_affordance", "draft": null, "quote": "I want to see the shape of that sound.", "detail": "" }]);
    let mut record = record(prose, json!({ "say": [{ "draft": 1 }], "gaps": gaps }), &["Back at the kettle."]);
    assert!(record["interpreter"].get("heard").is_none(), "the decision carries no `heard`: {}", record["interpreter"]);
    let (shown, omitted) = told(&record);
    for words in ["\"Back at the kettle.\"", "\"Fine, you win.\"", "\"I want to see the shape of that sound.\""] {
        assert!(shown.iter().any(|line| line.contains(words)), "{words}: {shown:?}");
    }
    assert!(omitted.is_empty(), "{omitted:?}");
    record["interpreter"]["heard"] = json!(["Back at the kettle, Heimdall? Fine, you win. I want to see the shape of that sound."]);
    assert_eq!(told(&record).0, shown, "an old record's `heard` is not read");
}

// ---------------------------------------------------------------------------------------------
// K33 (map 16.26): a refused close and a held draft are told, by the fixed table.

/// L1: each refused close she can correct is told as her record still showing the promise, and why; L4: a held draft is
/// told as not sent.
#[test]
fn k33_a_refused_close_and_a_held_draft_are_told() {
    let listed = json!([
        { "id": "c1", "entry": "e1", "status": "open", "to": "@deru:gamecult.org", "to_name": "Deru", "words": "I'll read it properly.", "needs": { "kind": "read", "request": { "kind": "web", "target": "https://ccrma.stanford.edu/~jos/pasp/" } } },
        { "id": "c2", "entry": "e2", "status": "open", "to": "@meta:gamecult.org", "to_name": "Meta", "words": "I'll look at #125.", "needs": null },
    ]);
    let refused = |promise: &str, reason: &str| json!({ "proposal": { "kind": "promise_close", "promise": promise, "how": "kept", "evidence": { "draft": 1 } }, "reason": reason });
    let record = json!({
        "interpreter": { "said": [], "refused": [], "gaps": [], "heard": [], "room": MINDS, "promises": listed, "unsent": [{ "draft": 2, "how": "declined", "quote": "I hold that one back", "words": "Deru, the waveguide part first." }, { "draft": 3, "how": "superseded", "quote": "later words", "words": "Deru, never mind." }] },
        "posted": [],
        "committed": { "closed": [], "refused": [refused("c1", "close_unquoted"), refused("c1", "needs_unread"), refused("c2", "needs_malformed"), refused("c2", "close_contradicted")] }
    });
    let (lines, omitted) = told(&record);
    assert_eq!(
        lines,
        [
            "- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"I hold that one back\". He had drafted: \"Deru, the waveguide part first.\".",
            "- His record still shows his promise to Deru, \"I'll read it properly.\", open: no words of his own thought that turn, outside what he wrote to send, took the close up, so it was not closed.",
            "- His record still shows his promise to Deru, \"I'll read it properly.\", open: keeping it needs him to read https://ccrma.stanford.edu/~jos/pasp/, and no read of it had come back to him before he wrote that line, so it was not kept.",
            "- His record still shows his promise to Meta, \"I'll look at #125.\", open: what keeping it needs was never recorded plainly, so it cannot be kept; he can withdraw it.",
            "- His record still shows his promise to Meta, \"I'll look at #125.\", open: his own thought held it as still owed, so it was not closed.",
        ],
        "{omitted:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// K49 (map 16.30.6): "reached" is derived once, by `settle`, for every row kind with words.

const SWARM: &str = "#swarm:gamecult.org";

/// Each line the decision said, as a receipt in its room.
fn posted_as_said(decision: &Value) -> Vec<Value> {
    decision["said"].as_array().into_iter().flatten().enumerate().map(|(at, line)| json!({ "event": (9 + at).to_string(), "room": line["room"], "text": line["text"] })).collect()
}

/// Soul's P4, inverted: two drafts in the same words, draft 2 said and an addressee gap naming draft 1. The receipt shows
/// the words in #minds, so the gap is not told; it is reported.
#[test]
fn k49_p4_a_gap_on_words_that_went_out_is_not_told() {
    let prose = "<typed>Morning, all of you.</typed> <typed>Morning, all of you.</typed>";
    let decision = answered(&packet(), prose, json!({ "say": [{ "draft": 2, "mentions": [], "in_reply_to": null, "holds": [], "promises": [] }], "gaps": [{ "kind": "addressee", "draft": 1, "quote": null, "detail": "" }] }));
    let outcome = outcome_of(&json!({ "interpreter": decision, "posted": posted_as_said(&decision), "edited": [] }), &crate::projection::select::Names::none()).unwrap();
    assert_eq!(outcome.lines(packet().forms), ["- #minds:gamecult.org has, from him: \"Morning, all of you.\"."]);
    assert!(outcome.omitted.iter().any(|why| why == "a gap of words a receipt shows reached #minds:gamecult.org: Morning, all of you."), "{:?}", outcome.omitted);
    // Negative: with no receipt, the gap is told.
    let unposted = outcome_of(&json!({ "interpreter": decision, "posted": [], "edited": [] }), &crate::projection::select::Names::none()).unwrap().lines(packet().forms);
    assert!(unposted.iter().any(|line| line.starts_with("- Nothing reached anyone.")), "{unposted:?}");
}

/// A record whose decision declines `text` in #minds, with an amendment adding `text` there (event `$ev-1`), the
/// actuator's `edited` receipts, and the room's `posted` ones.
fn declined_and_added(text: &str, edited: Value, posted: Value) -> Value {
    json!({
        "interpreter": {
            "room": MINDS, "said": [], "refused": [], "gaps": [],
            "amended": [{ "room": MINDS, "target": "a1", "draft": 1, "event": "$ev-1", "added": text }],
            "unsent": [{ "draft": 1, "how": "declined", "quote": "I keep it back", "words": text }],
        },
        "posted": posted,
        "edited": edited,
    })
}

fn declined_told(record: &Value) -> bool {
    outcome_of(record, &crate::projection::select::Names::none()).unwrap().lines(packet().forms).iter().any(|line| line.contains("he chose not to send it"))
}

/// Mutant k44-reached-ignores-addition: an addition the actuator made is a receipt that her words reached the room.
#[test]
fn k49_an_addition_receipt_counts_as_reached() {
    let record = declined_and_added("Sent at nine.", json!([{ "event": "$ev-1", "refusal": null }]), json!([]));
    assert!(!declined_told(&record), "{:?}", outcome_of(&record, &crate::projection::select::Names::none()).unwrap().lines(packet().forms));
    assert!(outcome_of(&record, &crate::projection::select::Names::none()).unwrap().omitted.iter().any(|why| why == "a declined draft of words a receipt shows reached #minds:gamecult.org: Sent at nine."));
}

/// Mutant k44-reached-any-room: a line posted in another room is no receipt for this one.
#[test]
fn k49_a_receipt_in_another_room_does_not_count() {
    let elsewhere = declined_and_added("Sent at nine.", json!([]), json!([{ "event": "40", "room": SWARM, "text": "Sent at nine." }]));
    assert!(declined_told(&elsewhere), "{:?}", outcome_of(&elsewhere, &crate::projection::select::Names::none()).unwrap().lines(packet().forms));
    let here = declined_and_added("Sent at nine.", json!([]), json!([{ "event": "40", "room": MINDS, "text": "Sent at nine." }]));
    assert!(!declined_told(&here), "the same receipt in #minds counts");
}

/// Mutant k44-reached-added-without-receipt: an addition the actuator refused, or never answered, did not reach the room.
#[test]
fn k49_an_addition_the_actuator_refused_did_not_reach() {
    for edited in [json!([{ "event": "$ev-1", "refusal": "too_long" }]), json!([{ "event": "$ev-2", "refusal": null }]), json!([])] {
        let record = declined_and_added("Sent at nine.", edited.clone(), json!([]));
        assert!(declined_told(&record), "{edited}: {:?}", outcome_of(&record, &crate::projection::select::Names::none()).unwrap().lines(packet().forms));
    }
}

/// Every row kind with words of hers that did not reach a room: with a sentinel posted in its room the row is omitted
/// and reported, and with the sentinel posted elsewhere it is told.
#[test]
fn k49_every_row_with_words_is_settled_by_its_room() {
    const SENTINEL: &str = "Osprey ledger at nine.";
    let decision = |extra: Value| {
        let mut decision = json!({ "room": MINDS, "said": [], "refused": [], "gaps": [], "amended": [], "unsent": [] });
        for (key, value) in extra.as_object().unwrap() {
            decision[key] = value.clone();
        }
        decision
    };
    let rows = [
        ("refused line", decision(json!({ "refused": [{ "reason": "over_lines", "text": SENTINEL, "draft": 3 }] }))),
        ("gap", decision(json!({ "gaps": [{ "kind": "elsewhere", "from": "draft", "draft": 1, "words": SENTINEL }] }))),
        ("unfinished draft", decision(json!({ "unfinished": SENTINEL }))),
        ("unfinished draft", decision(json!({ "cut_by_cap": [SENTINEL] }))),
        ("declined draft", decision(json!({ "unsent": [{ "draft": 1, "how": "declined", "quote": "I keep it back", "words": SENTINEL }] }))),
        ("held draft", decision(json!({ "refused": [{ "reason": "held", "text": SENTINEL, "draft": 1, "holds": [{ "who": "Meta" }] }] }))),
        ("unmade addition", decision(json!({ "refused": [{ "reason": "not_amendable", "text": SENTINEL, "draft": 1 }] }))),
    ];
    for (row, decision) in rows {
        let at = |room: &str| outcome_of(&json!({ "interpreter": decision, "posted": [{ "event": "40", "room": room, "text": SENTINEL }], "edited": [] }), &crate::projection::select::Names::none()).unwrap();
        let here = at(MINDS);
        let not_reached = |outcome: &Outcome| outcome.lines(packet().forms).into_iter().filter(|line| line.starts_with("- Nothing")).count();
        assert_eq!(not_reached(&here), 0, "{row}: {:?}", here.lines(packet().forms));
        if row == "held draft" {
            // K45: a held draft that reached its room is a broken hold, told and reported, never omitted.
            assert_eq!(here.hold_broken, [format!("{MINDS}: {SENTINEL}")], "{row}: {:?}", here.omitted);
        } else {
            assert!(here.omitted.iter().any(|why| why == &format!("a {row} of words a receipt shows reached {MINDS}: {SENTINEL}")), "{row}: {:?}", here.omitted);
        }
        let elsewhere = at(SWARM);
        assert_eq!(not_reached(&elsewhere), 1, "{row}: {:?}", elsewhere.lines(packet().forms));
        assert!(!elsewhere.omitted.iter().any(|why| why.contains("a receipt shows reached")), "{row}: {:?}", elsewhere.omitted);
    }
}

/// K49: no outcome loop decides "reached" on its own; `settle` holds the one receipt check.
#[test]
fn k49_reached_is_decided_once() {
    let own = include_str!("../outcome.rs");
    assert_eq!(own.matches("reached(room, text)").count(), 1, "settle is the only place a row is checked against the receipts");
    assert!(!own.contains("let reached = |text: &str|"), "no loop-local reached check");
}

// ---------------------------------------------------------------------------------------------
// K45 (map 16.30.2): a `Held` refusal is never omitted; its words reaching a room its hold covers are a broken hold.

/// A record with a `held` refusal and a receipt of its words in #minds, which the hold covers: she is told the hold was
/// broken, by whom it was asked, and it is reported. One decision cannot produce it after K45; the row exists so that a
/// leak by any other path is a record she sees. This replaces `k44_a_refusal_of_words_a_receipt_shows_is_not_told_as_unsent`.
#[test]
fn k45_a_broken_hold_is_told() {
    let text = "Hello, and welcome, we're glad you're here.";
    let record = |room: &str| json!({
        "interpreter": { "room": MINDS, "said": [], "gaps": [], "amended": [], "refused": [{ "act": "say", "draft": 1, "reason": "held", "text": text, "holds": [{ "who": "Meta", "by_id": "@meta:gamecult.org", "id": "h1" }] }] },
        "posted": [{ "event": "40", "room": room, "text": text }],
        "edited": [],
    });
    // Meta, as his bond names the operator (K53).
    let state = json!({ "affect": { "socialBonds": [{ "id": "bond-meta", "status": "active", "object": { "id": "operator", "kind": "person", "label": "Meta" } }] } });
    let operators = ["@meta:gamecult.org".to_owned()];
    let names = crate::projection::select::Names { state: &state, people: crate::projection::select::People { operators: &operators, minds: &[], own_sender: "@heimdall:gamecult.org" }, room: &crate::projection::select::Room::default() };
    let broken = outcome_of(&record(MINDS), &names).unwrap();
    assert_eq!(broken.lines(packet().forms)[0], "- #minds:gamecult.org has words he wrote that Meta asked him to hold there.", "{:?}", broken.lines(packet().forms));
    assert_eq!(broken.hold_broken, [format!("{MINDS}: {text}")]);
    assert!(!broken.lines(packet().forms).iter().any(|line| line.contains("not sent")), "never told as unsent");
    assert_eq!(broken.event(0, packet().forms, &[]), broken.told(0, packet().forms, usize::MAX), "it carries no words of hers or anyone's");
    // Negative: posted elsewhere, the hold is told as held, and nothing is broken.
    let held = outcome_of(&record(SWARM), &crate::projection::select::Names::none()).unwrap();
    assert!(held.lines(packet().forms).iter().any(|line| line == "- Nothing of this reached #minds:gamecult.org: Meta asked him to hold it, and it was not sent.") && held.hold_broken.is_empty(), "{:?}", held.lines(packet().forms));
}

/// K45: a `Held` refusal is always told, and two with the same text once.
#[test]
fn k45_a_held_refusal_is_never_omitted_and_told_once_by_its_text() {
    let refused = |draft: u64, text: &str| json!({ "act": "say", "draft": draft, "reason": "held", "text": text, "holds": [{ "who": "Meta", "id": "q3" }] });
    let record = json!({ "interpreter": { "room": MINDS, "said": [], "gaps": [], "amended": [], "refused": [refused(1, "Same words."), refused(2, "Same words."), refused(3, "Other words.")] }, "posted": [], "edited": [] });
    let outcome = outcome_of(&record, &crate::projection::select::Names::none()).unwrap();
    assert_eq!(outcome.len(), 2, "{:?}", outcome.lines(packet().forms));
    assert!(outcome.omitted.is_empty(), "{:?}", outcome.omitted);
}

// ---------------------------------------------------------------------------------------------
// K46 (map 16.30.3): the Projector's outcome line has no text slot.

/// The kind of a part, by an exhaustive match with no wildcard: a new variant of `Part` fails to compile here until it is
/// named, and `k46_every_part_has_an_event_without_its_words` then fails until `fixtures` lists it.
fn variant(part: &Part) -> &'static str {
    match part {
        Part::Said { .. } => "said",
        Part::Promise { .. } => "promise",
        Part::Refused { .. } => "refused",
        Part::Gap { .. } => "gap",
        Part::Unfinished { .. } => "unfinished",
        Part::Amended { .. } => "amended",
        Part::NotAmended { .. } => "not_amended",
        Part::NoteLeft(_) => "note_left",
        Part::NoteRefused(_) => "note_refused",
        Part::Failed => "failed",
        Part::BrokeAfter { .. } => "broke_after",
        Part::Closed { .. } => "closed",
        Part::StillOpen { .. } => "still_open",
        Part::NowUndone { .. } => "now_undone",
        Part::NotAnswered { .. } => "not_answered",
        Part::Declined { .. } => "declined",
        Part::HeldFor { .. } => "held_for",
        Part::HoldBroken { .. } => "hold_broken",
        Part::Read { .. } => "read",
        Part::ReadFailed { .. } => "read_failed",
        Part::ReadRefused { .. } => "read_refused",
    }
}

const VARIANTS: usize = 21;

const STRANGER: &str = "@stranger:example.org";

/// A person a row names (K53): the record's name, as `name_of` renders someone unbonded who spoke in the room under
/// `display`; and `who_of` over that room, she bound to them when `label` is some.
fn person(display: &str, label: Option<&str>) -> Person {
    use crate::projection::select::{Names, People, Room, RoomLine, spoken, who_of};
    let state = label.map_or_else(|| json!({}), |label| json!({ "affect": { "socialBonds": [{ "id": "bond-them", "status": "active", "object": { "id": STRANGER, "kind": "person", "label": label } }] } }));
    let room = Room { messages: vec![RoomLine { room: MINDS.into(), sender: STRANGER.into(), display: display.into(), text: "hi".into(), ..RoomLine::default() }], ..Room::default() };
    let names = Names { state: &state, people: People { operators: &[], minds: &[], own_sender: "@heimdall:gamecult.org" }, room: &room };
    Person::new(format!("{} ({STRANGER})", spoken(display)), who_of(STRANGER, &names))
}

/// Meta, as a bonded person's label names them: no quote marks in the Projector's form.
fn meta() -> Person {
    person("Meta", Some("Meta"))
}

/// Every row kind, and every arm that renders a different sentence, with `s` in every text of a record it carries and in
/// every read's target, and `who` in every person slot; and whether her told form shows those words (an echo, a held
/// draft, a pull request or commit read and a read of her own mind show none, by design).
fn fixtures(s: &str, who: &Person) -> Vec<(Part, bool)> {
    let w = || Words::new(format!("{s} at the door"));
    let room = || Some(MINDS.to_owned());
    let web = || ReadName::of(&ReadRequest::Web(format!("https://example.org/{s}")));
    let search = || ReadName::of(&ReadRequest::Repo(format!("GameCult/Bifrost?q={s} plover")));
    let mut out: Vec<(Part, bool)> = vec![(Part::Said { room: MINDS.into(), text: w() }, true), (Part::Promise { room: MINDS.into(), text: w() }, true)];
    for reason in [Refusal::OverLines, Refusal::NoRoom, Refusal::NotQuotable, Refusal::SecondAmend] {
        out.push((Part::Refused { reason, room: room(), text: w(), reach: false }, true));
        out.push((Part::Refused { reason, room: room(), text: w(), reach: true }, true));
    }
    out.push((Part::Refused { reason: Refusal::Echo, room: room(), text: w(), reach: false }, false));
    out.push((Part::Refused { reason: Refusal::Echo, room: room(), text: w(), reach: true }, false));
    for kind in [GapKind::Addressee, GapKind::Elsewhere, GapKind::MissingAffordance, GapKind::Unwritten] {
        out.push((Part::Gap { kind, room: room(), quote: Quote::Wrote(w()), reach: false }, true));
        out.push((Part::Gap { kind, room: room(), quote: Quote::Thought(w()), reach: false }, true));
    }
    out.push((Part::Gap { kind: GapKind::Addressee, room: room(), quote: Quote::Sent, reach: false }, false));
    out.push((Part::Gap { kind: GapKind::Elsewhere, room: room(), quote: Quote::Wrote(w()), reach: true }, true));
    for by_limit in [false, true] {
        out.push((Part::Unfinished { room: room(), text: w(), by_limit }, true));
    }
    for promise in [false, true] {
        out.push((Part::Amended { room: MINDS.into(), added: w(), promise }, true));
    }
    for refusal in [None, Some(EditRefusal::NotFound), Some(EditRefusal::NotHers), Some(EditRefusal::TooLong)] {
        out.push((Part::NotAmended { refusal, room: room(), added: w(), reach: false }, true));
    }
    out.push((Part::NoteLeft(w()), true));
    out.push((Part::NoteRefused(Refusal::Private), false));
    out.push((Part::NoteRefused(Refusal::SecondNote), false));
    out.push((Part::Failed, false));
    out.push((Part::BrokeAfter { room: room() }, false));
    for how in [How::Kept, How::Withdrawn, How::Released] {
        out.push((Part::Closed { how, to: Some(who.clone()), words: w(), room: MINDS.into(), by: Some(who.clone()) }, true));
    }
    for (reason, read) in [
        (StateRefusal::DraftNotSent, None),
        (StateRefusal::BlockedNotKeepable, None),
        (StateRefusal::ReleaseNotByPromisee, None),
        (StateRefusal::ReleaseBeforePromise, None),
        (StateRefusal::CloseContradicted, None),
        (StateRefusal::CloseUnquoted, None),
        (StateRefusal::NeedsUnread, Some(search())),
        (StateRefusal::NeedsUnread, Some(web())),
        (StateRefusal::NeedsUnread, None),
        (StateRefusal::NeedsMalformed, None),
        (StateRefusal::NotWherePromised, None),
        (StateRefusal::OutsidePutChanged, None),
    ] {
        for status in [Status::Open, Status::Blocked] {
            out.push((Part::StillOpen { reason, to: Some(who.clone()), words: w(), status, read: read.clone() }, true));
        }
    }
    out.push((Part::NowUndone { to: Some(who.clone()), words: w() }, true));
    out.push((Part::NowUndone { to: None, words: w() }, true));
    out.push((Part::NotAnswered { who: who.clone(), thought: w() }, true));
    out.push((Part::Declined { room: room(), text: w(), thought: w(), reach: false }, true));
    out.push((Part::Declined { room: room(), text: w(), thought: w(), reach: true }, true));
    out.push((Part::HeldFor { room: room(), askers: vec![who.clone()], text: w(), reach: false }, false));
    out.push((Part::HeldFor { room: room(), askers: vec![who.clone()], text: w(), reach: true }, false));
    out.push((Part::HoldBroken { room: MINDS.into(), askers: vec![who.clone()] }, false));
    for (request, shows) in [
        (ReadRequest::Web(format!("https://example.org/{s}")), true),
        (ReadRequest::Repo(format!("GameCult/Bifrost?q={s} plover")), true),
        (ReadRequest::Repo(format!("GameCult/Bifrost/docs/{s}.md")), true),
        (ReadRequest::Repo("GameCult/Bifrost#85".into()), false),
        (ReadRequest::Repo("GameCult/Bifrost@abc1234".into()), false),
        (ReadRequest::Repo(format!("GameCult/{s}")), true),
        (ReadRequest::Campaign(s.to_owned()), true),
        (ReadRequest::Mind(format!("{s} words")), false),
    ] {
        out.push((Part::Read { what: ReadName::of(&request) }, shows));
    }
    out.push((Part::ReadFailed { what: web(), failure: ReadFailure::NotFound }, true));
    for why in [ReadRefusal::InView, ReadRefusal::InViewNotFound, ReadRefusal::ReadsPerWake] {
        out.push((Part::ReadRefused { what: Some(search()), why }, true));
    }
    out.push((Part::ReadRefused { what: None, why: ReadRefusal::WebAddressNotInFrontOfHer }, false));
    out
}

/// K46: every part's event is free of the sentinel its record's texts and read targets carry, and its told form shows it
/// wherever the row shows her words. This replaces `k43_every_row_tells_her_words_and_its_event_carries_none`, and keeps
/// its check that an event is a whole sentence with no quote left in it.
#[test]
fn k46_every_part_has_an_event_without_its_words() {
    const S: &str = "ospreyledger";
    let parts = fixtures(S, &meta());
    let kinds: std::collections::BTreeSet<&str> = parts.iter().map(|(part, _)| variant(part)).collect();
    assert_eq!(kinds.len(), VARIANTS, "fixtures lists every variant: {kinds:?}");
    for pronouns in ["she/her", "he/him", "any"] {
        let her = crate::projection::select::forms(&json!({ "presentation": { "pronouns": pronouns } }));
        for (part, shows) in &parts {
            let (told, event) = (part.told(her, usize::MAX), part.event(her, &[]));
            assert!(!event.to_lowercase().contains(S), "{pronouns}: {part:?}: {event}");
            assert!(!event.contains('"') && !event.contains("  ") && !event.contains(" .") && !event.contains("..") && event.ends_with(['.', ':']), "{pronouns}: {event}");
            assert!(!event.contains("example.org") && !event.contains("plover") && !event.contains("Bifrost"), "{pronouns}: no address, search word or repo outside her domain: {event}");
            assert_eq!(told.contains(S), *shows, "{pronouns}: {part:?}: {told}");
        }
    }
    // Her own repos and campaigns are named to the Projector, and only hers.
    let her = packet().forms;
    let read = |request: ReadRequest| Part::Read { what: ReadName::of(&request) };
    let repo = |target: &str| read(ReadRequest::Repo(target.into()));
    let domain = ["GameCult/Bifrost".to_owned(), "a-campaign".to_owned()];
    assert_eq!(repo(&format!("GameCult/Bifrost?q={S} plover")).event(her, &domain), "- He read a search of GameCult/Bifrost.");
    assert_eq!(repo(&format!("GameCult/bifrost/docs/{S}.md")).event(her, &domain), "- He read a file in GameCult/bifrost.");
    assert_eq!(repo("GameCult/Bifrost#85").event(her, &domain), "- He read pull request #85 in GameCult/Bifrost.");
    assert_eq!(repo("GameCult/Bifrost#85").event(her, &[]), "- He read a pull request in a GameCult repo.");
    assert_eq!(repo("GameCult/Bifrost").event(her, &domain), "- He read GameCult/Bifrost on the forge.");
    assert_eq!(repo(&format!("GameCult/{S}")).event(her, &domain), "- He read a GameCult repo on the forge.");
    assert_eq!(read(ReadRequest::Campaign("a-campaign".into())).event(her, &domain), "- He read what was ruled lately in a-campaign.");
    assert_eq!(read(ReadRequest::Campaign("b-campaign".into())).event(her, &domain), "- He read what was ruled lately in a campaign.");
    assert_eq!(read(ReadRequest::Mind("the kettle".into())).event(her, &domain), "- He read his own mind.");
}

/// K53 (map 16.31.5): every person slot of every row names them to the Projector by `Who` alone. A stranger whose display
/// name is a sentence is the first three of its words, quoted, and never its fourth or their Matrix id; her told form
/// names them as the record does, whole.
#[test]
fn k53_every_part_names_by_who() {
    const NAME: &str = "kestrel heron plover gannet skua";
    let parts = fixtures("ospreyledger", &person(NAME, None));
    let names_someone = |part: &Part| matches!(part, Part::Closed { .. } | Part::StillOpen { .. } | Part::HeldFor { .. } | Part::HoldBroken { .. } | Part::NowUndone { to: Some(_), .. } | Part::NotAnswered { .. });
    assert!(parts.iter().filter(|(part, _)| names_someone(part)).count() > 20, "the rows with a person slot are listed");
    for pronouns in ["she/her", "he/him", "any"] {
        let her = crate::projection::select::forms(&json!({ "presentation": { "pronouns": pronouns } }));
        for (part, _) in &parts {
            let (told, event) = (part.told(her, usize::MAX), part.event(her, &[]));
            assert!(!event.contains("gannet") && !event.contains("skua") && !event.contains(STRANGER) && !event.contains("example.org"), "{pronouns}: {part:?}: {event}");
            assert_eq!(event.contains("\"kestrel heron plover\""), names_someone(part), "{pronouns}: {event}");
            assert_eq!(told.contains(&format!("\"{NAME}\" ({STRANGER})")), names_someone(part), "{pronouns}: {told}");
        }
    }
    // A bonded person is named by her bond, whatever their display name says.
    let bonded = Part::HoldBroken { room: MINDS.into(), askers: vec![person(NAME, Some("Kestrel, the harbour pilot"))] };
    assert_eq!(bonded.event(crate::projection::select::forms(&json!({})), &[]), "- #minds:gamecult.org has words they wrote that Kestrel, the harbour pilot asked them to hold there.");
}

/// K46: `Words` has no `Display`, `AsRef<str>` or `Deref`, so no format string and no `&str` borrow reads one; only
/// `Form::words` does. Checked when this module compiles, as `static_assertions::assert_not_impl_any!` does: a probe trait
/// is implemented twice for a type that has the trait, so its `_` cannot be inferred and the module does not compile. (A
/// `compile_fail` doctest cannot name a private type, so it would pass for the wrong reason.)
#[test]
fn k46_words_cannot_be_formatted_or_borrowed_as_text() {
    trait NotDisplay<A> {
        fn probe() {}
    }
    impl<T: ?Sized> NotDisplay<()> for T {}
    impl<T: ?Sized + std::fmt::Display> NotDisplay<u8> for T {}
    let () = <Words as NotDisplay<_>>::probe();
    trait NotAsStr<A> {
        fn probe() {}
    }
    impl<T: ?Sized> NotAsStr<()> for T {}
    impl<T: ?Sized + AsRef<str>> NotAsStr<u8> for T {}
    let () = <Words as NotAsStr<_>>::probe();
    trait NotDeref<A> {
        fn probe() {}
    }
    impl<T: ?Sized> NotDeref<()> for T {}
    impl<T: ?Sized + std::ops::Deref> NotDeref<u8> for T {}
    let () = <Words as NotDeref<_>>::probe();
    assert_eq!(format!("{:?}", Words::new("ospreyledger".into())), "Words(12 bytes)", "its Debug shows no words either");
}

// ---------------------------------------------------------------------------------------------
// K63 (map 16.33.5): one draft, one row; a draft that did not go out is one she had drafted.

/// A reach naming draft 1, as the Interpreter's gap carries it.
fn reach_on_1(text: &str) -> Value {
    json!({ "kind": "missing_affordance", "from": "draft", "draft": 1, "words": text })
}

/// A reach naming a draft some row tells is a clause of that row, whatever kept the draft back.
#[test]
fn k63_a_reach_is_a_clause_of_its_drafts_row() {
    let text = "I'll send the render tonight.";
    let clause = format!("It reaches for something he has no way to do from here. He had drafted: \"{text}\".");
    let refused = |reason: &str| json!({ "interpreter": { "room": MINDS, "said": [], "refused": [{ "act": "say", "draft": 1, "text": text, "reason": reason, "holds": [{ "who": "Meta", "id": "h1" }] }], "gaps": [reach_on_1(text)] }, "posted": [] });
    for (reason, row) in [("over_lines", "he had already sent two lines that turn."), ("undecided", "what was to become of it was never settled, so it was not sent."), ("not_quotable", "the line he meant to reply to is not one he can reply to here.")] {
        let (lines, omitted) = told(&refused(reason));
        assert_eq!(lines, [format!("- Nothing of this reached #minds:gamecult.org: {row} {clause}")], "{reason}: {omitted:?}");
    }
    // A held draft shows none of its words; the clause is still its own.
    assert_eq!(told(&refused("held")).0, ["- Nothing of this reached #minds:gamecult.org: Meta asked him to hold it, and it was not sent. It reaches for something he has no way to do from here."]);
    // An echo shows none either.
    assert_eq!(told(&refused("echo")).0, ["- Nothing reached #minds:gamecult.org. What he wrote was mostly the words he had just been sent, so none of it was sent. It reaches for something he has no way to do from here."]);
    let declined = json!({ "interpreter": { "room": MINDS, "said": [], "refused": [], "gaps": [reach_on_1(text)], "unsent": [{ "draft": 1, "how": "declined", "words": text, "quote": "Not tonight after all" }] }, "posted": [] });
    assert_eq!(told(&declined).0, [format!("- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"Not tonight after all\". {clause}")]);
    let elsewhere = json!({ "interpreter": { "room": MINDS, "said": [], "refused": [], "gaps": [reach_on_1(text), { "kind": "elsewhere", "from": "draft", "draft": 1, "words": text }] }, "posted": [] });
    assert_eq!(told(&elsewhere).0, [format!("- Nothing reached anyone. He meant this for another room or another time, and nothing carries it there; it arrives only if he sends it there. {clause}")]);
    // Two held refusals of one text are one row, and a reach on either is its clause.
    let twice = json!({ "interpreter": { "room": MINDS, "said": [], "refused": [{ "act": "say", "draft": 2, "text": text, "reason": "held", "holds": [] }, { "act": "say", "draft": 1, "text": text, "reason": "held", "holds": [] }], "gaps": [reach_on_1(text)] }, "posted": [] });
    let lines = told(&twice).0;
    assert!(lines.len() == 1 && lines[0].ends_with("It reaches for something he has no way to do from here."), "{lines:?}");
}

/// A reach naming a draft no row tells (superseded) is its own row, as one she had drafted; a reach naming a line that went
/// out is a promise, unchanged; and a reach in her thought is its own row beside it.
#[test]
fn k63_a_said_line_with_a_gap_keeps_both() {
    let text = "Missed you too. I'll send the render tonight.";
    let superseded = json!({ "interpreter": { "room": MINDS, "said": [], "refused": [], "gaps": [reach_on_1(text)], "unsent": [{ "draft": 1, "how": "superseded", "words": text, "quote": "Better to say it plainly" }] }, "posted": [] });
    assert_eq!(told(&superseded).0, [format!("- Nothing happened. He reached for something he has no way to do from here, now or later, and it will not happen by itself. That he wanted it is kept in his record; no one has taken it up. He had drafted: \"{text}\".")]);
    let said = json!({ "interpreter": { "room": MINDS, "said": [{ "room": MINDS, "text": text }], "refused": [], "gaps": [reach_on_1(text), { "kind": "missing_affordance", "from": "thought", "words": "I want to hear the kettle myself" }] }, "posted": [{ "event": "40", "room": MINDS, "text": text }] });
    let (lines, omitted) = told(&said);
    assert_eq!(lines, ["- Nothing happened. He reached for something he has no way to do from here, now or later, and it will not happen by itself. In his thought: \"I want to hear the kettle myself\". That he wanted it is kept in his record; no one has taken it up.".to_owned(), format!("- #minds:gamecult.org has, from him: \"{text}\". It promises something he has no way to do, now or later, and it will not happen by itself. The line stands as he wrote it; he can add to it.")], "{omitted:?}");
}
