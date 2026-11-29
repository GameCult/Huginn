use serde_json::{Value, json};

use super::*;

const MINDS: &str = "#minds:gamecult.org";

/// What she is told after `record` alone is her trace: the items it holds that she has not been told come from the one derivation, not from the record's own fields.
fn outcome_trace(record: &Value) -> Outcome {
    let mut record = record.clone();
    record["seq"] = json!(0);
    crate::projection::history(std::slice::from_ref(&record)).last_outcome.and_then(|last| outcome_of(&last)).expect("a record")
}

// ---------------------------------------------------------------------------------------------
// K49 (map 16.30.6): "reached" is derived once, by `settle`, for every row kind with words.

const SWARM: &str = "#swarm:gamecult.org";

/// Each line the decision said, as a receipt in its room.
fn posted_as_said(decision: &Value) -> Vec<Value> {
    decision["said"].as_array().into_iter().flatten().enumerate().map(|(at, line)| json!({ "event": (9 + at).to_string(), "room": line["room"], "text": line["text"] })).collect()
}

/// A record whose decision leaves `text` unfinished in #minds, with an amendment adding `text` there (event `$ev-1`), the
/// actuator's `edited` receipts, and the room's `posted` ones.
fn unfinished_and_added(text: &str, edited: Value, posted: Value) -> Value {
    json!({
        "interpreter": {
            "room": MINDS, "said": [], "refused": [], "gaps": [], "unfinished": text,
            "amended": [{ "room": MINDS, "target": "a1", "draft": 1, "event": "$ev-1", "added": text }],
        },
        "posted": posted,
        "edited": edited,
    })
}

/// K49: no outcome loop decides "reached" on its own; `settle` holds the one receipt check.
#[test]
fn k49_reached_is_decided_once() {
    let own = include_str!("../outcome.rs");
    assert_eq!(own.matches("reached(room, text)").count(), 1, "settle is the only place a row is checked against the receipts");
    assert!(!own.contains("let reached = |text: &str|"), "no loop-local reached check");
}

// ---------------------------------------------------------------------------------------------
// K46 (map 16.30.3): the Projector's outcome line has no text slot.

/// The kind of a part, by an exhaustive match with no wildcard: a new variant of `Part` fails to compile here until it is
/// named, and `k46_every_part_has_an_event_without_its_words` then fails until `fixtures` lists it.
fn variant(part: &Part) -> &'static str {
    match part {
        Part::Said { .. } => "said",
        Part::SaidUnbacked { .. } => "said_unbacked",
        Part::Refused { .. } => "refused",
        Part::Gap { .. } => "gap",
        Part::Unfinished { .. } => "unfinished",
        Part::Unsent { .. } => "not_sent",
        Part::Unknown { .. } => "unknown",
        Part::Amended { .. } => "amended",
        Part::NotAmended { .. } => "not_amended",
        Part::NoteLeft(_) => "note_left",
        Part::NoteRefused(_) => "note_refused",
        Part::Failed => "failed",
        Part::NotKept => "not_kept",
        Part::SetAside { .. } => "set_aside",
        Part::BrokeAfter { .. } => "broke_after",
        Part::Read { .. } => "read",
        Part::ReadFailed { .. } => "read_failed",
        Part::ReadRefused { .. } => "read_refused",
    }
}

const VARIANTS: usize = 18;

/// Every row kind, and every arm that renders a different sentence, with `s` in every text of a record it carries and in
/// every read's target; and whether her told form shows those words (an echo, a held
/// draft, a pull request or commit read and a read of her own mind show none, by design).
fn fixtures(s: &str) -> Vec<(Part, bool)> {
    let w = || Words::new(format!("{s} at the door"));
    let room = || Some(MINDS.to_owned());
    let web = || ReadName::of(&ReadRequest::Web(format!("https://example.org/{s}")));
    let search = || ReadName::of(&ReadRequest::Repo(format!("GameCult/Bifrost?q={s} plover")));
    let mut out: Vec<(Part, bool)> = vec![(Part::Said { room: MINDS.into(), text: w() }, true), (Part::SaidUnbacked { room: MINDS.into(), text: w() }, true)];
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
        out.push((Part::Unsent { room: room(), text: w(), reach: by_limit }, true));
    }
    for unbacked in [false, true] {
        out.push((Part::Amended { room: MINDS.into(), added: w(), unbacked }, true));
    }
    for refusal in [None, Some(EditRefusal::NotFound), Some(EditRefusal::NotHers), Some(EditRefusal::TooLong)] {
        out.push((Part::NotAmended { refusal, room: room(), added: w(), reach: false }, true));
    }
    out.push((Part::Unknown { room: room(), text: w() }, true));
    out.push((Part::NoteLeft(w()), true));
    out.push((Part::NoteRefused(Refusal::Private), false));
    out.push((Part::NoteRefused(Refusal::SecondNote), false));
    out.push((Part::Failed, false));
    out.push((Part::NotKept, false));
    out.push((Part::SetAside { room: room(), line: Some(("Nibu".to_owned(), w())) }, true));
    out.push((Part::SetAside { room: room(), line: None }, false));
    out.push((Part::BrokeAfter { room: room() }, false));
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

// ---------------------------------------------------------------------------------------------
// T5 (map 16.35.6, 16.35.12): a draft that did not go out is said plainly, derived by code from the drafts, with no label.

