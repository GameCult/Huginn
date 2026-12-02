use serde_json::json;

use super::*;
use crate::projection::select::forms;

// ---------------------------------------------------------------------------------------------
// K46 (map 16.30.3): the Projector's outcome line has no text slot.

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
// A2 (map 16.38.2, item 7): what she is told is read from the rows since her last wake began.

fn receipt(seq: u64, tool: &str, status: &str, fields: serde_json::Value) -> Value {
    json!({ "agent": "receipt", "seq": seq, "receipt": { "tool": tool, "status": status, "fields": fields } })
}

/// Every row from the start of her last completed wake on is told; a failed wake is told once however many failed; a row
/// that tells nothing (a call, a send's own row) is not; and a wake that began after a row moves the window past it.
#[test]
fn told_is_every_row_since_her_last_wake_began() {
    let mut records = vec![
        receipt(0, "say", "ok", json!({ "room": "#a", "text": "OLDLINE" })),
        json!({ "rooms": [], "held": [], "seq": 1, "began": 0, "status": "completed" }),
        receipt(2, "say", "refused", json!({ "room": "#a", "text": "REFUSEDLINE", "refusal": "RoomMoved" })),
        json!({ "agent": "say", "seq": 3, "room": "#a", "text": "REFUSEDLINE", "status": "refused" }),
        json!({ "agent": "call", "seq": 4 }),
        json!({ "kind": "interpreter", "status": "error", "seq": 5 }),
        json!({ "rooms": [], "held": [], "seq": 6, "began": 2, "status": "completed" }),
        json!({ "rooms": [], "held": [], "seq": 7, "failed": "x" }),
        json!({ "rooms": [], "held": [], "seq": 8, "failed": "y" }),
    ];
    let told = told(&records);
    assert_eq!(told.iter().map(|row| row["seq"].as_u64().unwrap()).collect::<Vec<_>>(), [2, 5, 7, 8], "{told:?}");
    let lines = outcome_of(&told).unwrap().lines(forms(&json!({})));
    assert_eq!(lines.iter().filter(|line| line.contains("broke off")).count(), 1, "{lines:?}");
    assert!(lines.iter().any(|line| line.contains("REFUSEDLINE") && line.contains("did not go out")) && !lines.iter().any(|line| line.contains("OLDLINE")), "{lines:?}");
    assert!(lines.iter().any(|line| line.contains("was not kept")), "{lines:?}");
    records.push(json!({ "rooms": [], "held": [], "seq": 9, "began": 9, "status": "completed" }));
    assert!(super::told(&records).is_empty(), "the next completed wake moves the window past them");
    // A wake recorded before wakes said where they began opens the window one past its own place.
    let old = vec![json!({ "set_aside": [], "seq": 0 }), json!({ "rooms": [], "held": [], "seq": 1 }), json!({ "set_aside": [{ "room": "#a" }], "seq": 2 })];
    assert_eq!(super::told(&old), [old[2].clone()]);
}

/// A receipt no row names is omitted and reported, never guessed at; the event form carries none of her words.
#[test]
fn an_unnamed_receipt_is_reported_and_the_event_form_has_no_words() {
    let rows = [receipt(0, "say", "ok", json!({ "room": "#a", "text": "SAIDLINE" })), receipt(1, "dance", "ok", json!({})), receipt(2, "shell", "ok", json!({ "wrote": ["/opt/commons/handoff/x"] })), receipt(3, "read", "ok", json!({ "kind": "repo", "target": "GameCult/Huginn#12" }))];
    let outcome = outcome_of(&rows).unwrap();
    assert_eq!(outcome.omitted.len(), 1, "{:?}", outcome.omitted);
    let her = forms(&json!({}));
    let events: Vec<String> = (0..outcome.len()).map(|at| outcome.event(at, her, &[])).collect();
    assert!(events.iter().all(|line| !line.contains("SAIDLINE") && !line.contains("/opt/commons") && !line.contains('"')), "{events:?}");
    assert!(outcome.lines(her).iter().any(|line| line.contains("/opt/commons/handoff/x")), "she is told what she wrote");
}
