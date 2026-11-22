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
    assert_eq!(over, ["- Nothing of this reached #minds:gamecult.org: he had already sent two lines that turn. He wrote: \"Three.\".", "- #minds:gamecult.org has, from him: \"One.\".", "- #minds:gamecult.org has, from him: \"Two.\"."], "what did not happen first, then what did");
}

/// K20: a line refused for replying to no line he may reply to is told as what it was, with his words.
#[test]
fn a_line_replying_to_no_listed_line_is_told_with_his_draft() {
    let (lines, omitted) = told(&record("<typed>Passing it on.</typed>", json!({ "say": [{ "draft": 1, "in_reply_to": "q9" }], "gaps": [] }), &[]));
    assert_eq!(lines, ["- Nothing of this reached #minds:gamecult.org: the line he meant to reply to is not one he can reply to here. He wrote: \"Passing it on.\"."]);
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
            "- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"If Kiko asks again\". He wrote: \"Fine, you win.\".",
        ]
    );
    assert!(lines.iter().all(|line| !line.contains("MODEL-DETAIL")), "the model's detail is never what he is told");
    assert_eq!(omitted.len(), 1, "the unlocated gap is omitted and reported: {omitted:?}");
    assert!(omitted[0].contains("\"tell\""), "{omitted:?}");
    let drafted = |kind: &str| told(&record("<typed>Tell her the render is late.</typed>", json!({ "say": [], "gaps": [{ "kind": kind, "draft": 1, "quote": null, "detail": "" }] }), &[])).0;
    assert_eq!(drafted("addressee"), ["- Nothing reached anyone. He meant to send this and it was unclear to whom: \"Tell her the render is late.\"."]);
    assert_eq!(drafted("elsewhere"), ["- Nothing reached anyone. He meant this for another room or another time, and nothing carries it there; it arrives only if he sends it there: \"Tell her the render is late.\"."]);
}

#[test]
fn a_promise_is_told_as_the_room_having_it_and_what_will_not_happen_by_itself() {
    let text = "Missed you too. I'll send the render tonight.";
    let promise = json!({ "interpreter": { "heard": [], "room": MINDS, "said": [{ "room": MINDS, "text": text }], "refused": [], "gaps": [{ "kind": "missing_affordance", "from": "draft", "draft": 1, "words": text }] }, "posted": [{ "event": "40", "room": MINDS, "text": text }] });
    let (lines, omitted) = told(&promise);
    assert_eq!(lines, ["- #minds:gamecult.org has, from him: \"Missed you too. I'll send the render tonight.\". It promises something he has no way to do, now or later, and it will not happen by itself. The line stands as he wrote it; he can add to it."], "told once, as a promise");
    assert!(omitted.is_empty(), "{omitted:?}");
    let unsent = json!({ "interpreter": { "heard": [], "room": MINDS, "said": [], "refused": [], "gaps": [{ "kind": "missing_affordance", "from": "draft", "draft": 1, "words": text }] }, "posted": [] });
    assert_eq!(told(&unsent).0, ["- Nothing happened. He reached for something he has no way to do from here, now or later, and it will not happen by itself. He wrote: \"Missed you too. I'll send the render tonight.\". That he wanted it is kept in his record; no one has taken it up."], "no receipt, no promise row");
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
    assert_eq!(lines, ["- Nothing of this reached #minds:gamecult.org: the turn ended before he finished writing it. He wrote: \"I was about to tell you that\"."]);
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
        assert_eq!(lines, [format!("- Nothing changed in #minds:gamecult.org: {why} He wrote: \"Couldn't send it after all.\".")]);
    }
    let (lines, omitted) = told(&amended("a1", json!([])));
    assert!(lines.is_empty() && omitted[0].contains("no receipt"), "an amendment nothing says was made is not told as made: {lines:?} {omitted:?}");
    let (off, _) = told(&amended("zz", json!([])));
    assert_eq!(off, ["- Nothing changed, and nothing reached #minds:gamecult.org: the line he meant to add to is not one he can add to here. He wrote: \"Couldn't send it after all.\"."]);
}

#[test]
fn a_note_to_self_is_told_as_left_and_never_as_read() {
    let prose = "Then I stop for now. <typed>The kettle wants a softer attack.</typed> <typed>And the door.</typed>";
    let note = |suggest: Value| record(prose, crate::projection::interpret::tests::holding_the_rest(json!({ "say": [], "gaps": [], "suggest": suggest }), prose, "Then I stop for now"), &[]);
    let (left, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }])));
    assert_eq!(left, ["- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"Then I stop for now\". He wrote: \"And the door.\".", "- He left Self a note: \"The kettle wants a softer attack.\". It waits in Self's inbox until Self reads it; nothing tells him when, and nothing in it happens by itself."]);
    let (private, _) = told(&note(json!([{ "kind": "idea", "draft": 1, "about": null, "private": true }])));
    assert_eq!(private, ["- No note was left: it carried something he may not pass on.", "- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"Then I stop for now\". He wrote: \"And the door.\"."]);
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
    let told = |text: &str| Some(spoken(text));
    let event = |_: &str| -> Option<String> { None };
    for record in every_row() {
        let outcome = outcome_of(&record).unwrap();
        for part in &outcome.parts {
            for (form, quoted) in [("told", &told as &dyn Fn(&str) -> Option<String>), ("event", &event)] {
                let (reached, rest) = (part.reached(her, quoted), part.rest(her, quoted));
                let line = if form == "told" { part.told(her, usize::MAX) } else { part.event(her) };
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

/// K43 (map 16.29.10): one table, two forms. The told form carries her words; the event form is the same row with every
/// quote clause removed, so it holds no quotation and none of her words, and a row with no quote is the same in both.
#[test]
fn k43_every_row_tells_her_words_and_its_event_carries_none() {
    for pronouns in ["she/her", "he/him", "any"] {
        let her = crate::projection::select::forms(&json!({ "presentation": { "pronouns": pronouns } }));
        let mut quoted = 0;
        for record in every_row() {
            let outcome = outcome_of(&record).unwrap();
            for at in 0..outcome.len() {
                let (told, event) = (outcome.told(at, her, usize::MAX), outcome.event(at, her));
                assert!(!event.contains('"') && !event.contains("  ") && !event.contains(" .") && !event.contains("..") && event.ends_with(['.', ':']), "{pronouns}: {event}");
                if told.contains('"') {
                    quoted += 1;
                    assert_ne!(told, event, "{pronouns}");
                } else {
                    assert_eq!(told, event, "{pronouns}: a row with no quote has one form");
                }
            }
        }
        assert!(quoted >= 10, "{pronouns}: {quoted}");
    }
}

#[test]
fn no_row_says_as_her_own_recorded_as_queued_or_landed() {
    for pronouns in ["she/her", "he/him", "any"] {
        let her = crate::projection::select::forms(&json!({ "presentation": { "pronouns": pronouns } }));
        for record in every_row() {
            for line in outcome_of(&record).unwrap().lines(her) {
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
        { "id": "c1", "entry": "e1", "status": "open", "to_name": "Deru", "words": "I'll read it properly.", "needs": { "kind": "read", "request": { "kind": "web", "target": "https://ccrma.stanford.edu/~jos/pasp/" } } },
        { "id": "c2", "entry": "e2", "status": "open", "to_name": "Meta", "words": "I'll look at #125.", "needs": null },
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
            "- Nothing of this reached #minds:gamecult.org: he chose not to send it. In his thought: \"I hold that one back\". He wrote: \"Deru, the waveguide part first.\".",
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
    let outcome = outcome_of(&json!({ "interpreter": decision, "posted": posted_as_said(&decision), "edited": [] })).unwrap();
    assert_eq!(outcome.lines(packet().forms), ["- #minds:gamecult.org has, from him: \"Morning, all of you.\"."]);
    assert!(outcome.omitted.iter().any(|why| why == "a gap of words a receipt shows reached #minds:gamecult.org: Morning, all of you."), "{:?}", outcome.omitted);
    // Negative: with no receipt, the gap is told.
    let unposted = outcome_of(&json!({ "interpreter": decision, "posted": [], "edited": [] })).unwrap().lines(packet().forms);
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
    outcome_of(record).unwrap().lines(packet().forms).iter().any(|line| line.contains("he chose not to send it"))
}

/// Mutant k44-reached-ignores-addition: an addition the actuator made is a receipt that her words reached the room.
#[test]
fn k49_an_addition_receipt_counts_as_reached() {
    let record = declined_and_added("Sent at nine.", json!([{ "event": "$ev-1", "refusal": null }]), json!([]));
    assert!(!declined_told(&record), "{:?}", outcome_of(&record).unwrap().lines(packet().forms));
    assert!(outcome_of(&record).unwrap().omitted.iter().any(|why| why == "a declined draft of words a receipt shows reached #minds:gamecult.org: Sent at nine."));
}

/// Mutant k44-reached-any-room: a line posted in another room is no receipt for this one.
#[test]
fn k49_a_receipt_in_another_room_does_not_count() {
    let elsewhere = declined_and_added("Sent at nine.", json!([]), json!([{ "event": "40", "room": SWARM, "text": "Sent at nine." }]));
    assert!(declined_told(&elsewhere), "{:?}", outcome_of(&elsewhere).unwrap().lines(packet().forms));
    let here = declined_and_added("Sent at nine.", json!([]), json!([{ "event": "40", "room": MINDS, "text": "Sent at nine." }]));
    assert!(!declined_told(&here), "the same receipt in #minds counts");
}

/// Mutant k44-reached-added-without-receipt: an addition the actuator refused, or never answered, did not reach the room.
#[test]
fn k49_an_addition_the_actuator_refused_did_not_reach() {
    for edited in [json!([{ "event": "$ev-1", "refusal": "too_long" }]), json!([{ "event": "$ev-2", "refusal": null }]), json!([])] {
        let record = declined_and_added("Sent at nine.", edited.clone(), json!([]));
        assert!(declined_told(&record), "{edited}: {:?}", outcome_of(&record).unwrap().lines(packet().forms));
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
        ("held draft", decision(json!({ "refused": [{ "reason": "held", "text": SENTINEL, "draft": 1, "hold": { "who": "Meta" } }] }))),
        ("unmade addition", decision(json!({ "refused": [{ "reason": "not_amendable", "text": SENTINEL, "draft": 1 }] }))),
    ];
    for (row, decision) in rows {
        let at = |room: &str| outcome_of(&json!({ "interpreter": decision, "posted": [{ "event": "40", "room": room, "text": SENTINEL }], "edited": [] })).unwrap();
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
        "interpreter": { "room": MINDS, "said": [], "gaps": [], "amended": [], "refused": [{ "act": "say", "draft": 1, "reason": "held", "text": text, "hold": { "who": "Meta", "id": "h1" } }] },
        "posted": [{ "event": "40", "room": room, "text": text }],
        "edited": [],
    });
    let broken = outcome_of(&record(MINDS)).unwrap();
    assert_eq!(broken.lines(packet().forms)[0], "- #minds:gamecult.org has words he wrote that Meta asked him to hold there.", "{:?}", broken.lines(packet().forms));
    assert_eq!(broken.hold_broken, [format!("{MINDS}: {text}")]);
    assert!(!broken.lines(packet().forms).iter().any(|line| line.contains("not sent")), "never told as unsent");
    assert_eq!(broken.event(0, packet().forms), broken.told(0, packet().forms, usize::MAX), "it carries no words of hers or anyone's");
    // Negative: posted elsewhere, the hold is told as held, and nothing is broken.
    let held = outcome_of(&record(SWARM)).unwrap();
    assert!(held.lines(packet().forms).iter().any(|line| line == "- Nothing of this reached #minds:gamecult.org: Meta asked him to hold it, and it was not sent.") && held.hold_broken.is_empty(), "{:?}", held.lines(packet().forms));
}

/// K45: a `Held` refusal is always told, and two with the same text once.
#[test]
fn k45_a_held_refusal_is_never_omitted_and_told_once_by_its_text() {
    let refused = |draft: u64, text: &str| json!({ "act": "say", "draft": draft, "reason": "held", "text": text, "hold": { "who": "Meta", "id": "q3" } });
    let record = json!({ "interpreter": { "room": MINDS, "said": [], "gaps": [], "amended": [], "refused": [refused(1, "Same words."), refused(2, "Same words."), refused(3, "Other words.")] }, "posted": [], "edited": [] });
    let outcome = outcome_of(&record).unwrap();
    assert_eq!(outcome.len(), 2, "{:?}", outcome.lines(packet().forms));
    assert!(outcome.omitted.is_empty(), "{:?}", outcome.omitted);
}
