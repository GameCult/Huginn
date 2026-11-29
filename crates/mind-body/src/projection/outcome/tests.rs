use serde_json::{Value, json};

use super::*;

// ---------------------------------------------------------------------------------------------
// K49 (map 16.30.6): "reached" is derived once, by `settle`, for every row kind with words.

/// K49: no outcome loop decides "reached" on its own; `settle` holds the one receipt check.
#[test]
fn k49_reached_is_decided_once() {
    let own = include_str!("../outcome.rs");
    assert_eq!(own.matches("reached(room, text)").count(), 1, "settle is the only place a row is checked against the receipts");
    assert!(!own.contains("let reached = |text: &str|"), "no loop-local reached check");
}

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
// K63 (map 16.33.5): one draft, one row; a draft that did not go out is one she had drafted.

// ---------------------------------------------------------------------------------------------
// T5 (map 16.35.6, 16.35.12): a draft that did not go out is said plainly, derived by code from the drafts, with no label.

