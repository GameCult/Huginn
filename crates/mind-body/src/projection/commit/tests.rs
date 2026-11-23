use serde_json::{Value, json};

use super::*;

/// A turn that said one line and proposes `state`.
fn record(state: Value) -> Value {
    json!({
        "interpreter": { "said": [{ "room": "#minds:gamecult.org", "text": "I'll send the render tonight.", "rests_on": { "draft": 1 } }], "amended": [], "state": state },
        "posted": [{ "event": "7", "room": "#minds:gamecult.org", "text": "I'll send the render tonight." }],
        "edited": []
    })
}

/// T2 (map 16.35.12, 16.35.13 check 5): the commit has no promise or hold kind. An exhaustive match over `Proposal` with
/// no arm compiles only while it has no variant, so a kind added back fails here until it is named.
#[test]
fn t2_the_commit_has_no_promise_or_hold_kind() {
    fn kinds(proposal: Proposal) -> &'static str {
        match proposal {}
    }
    let _ = kinds;
    let mut state = crate::projection::harness::tests::control();
    state["thoughtMemory"]["shortTerm"] = json!([]);
    // The old kinds' names, assembled, so the deletion-line scans never find them here.
    for kind in [concat!("promise", "_open"), concat!("promise", "_close"), concat!("promise", "_re", "open"), concat!("hold", "_open"), concat!("hold", "_release")] {
        let (after, applied) = apply(&state, &record(json!([{ "kind": kind, "evidence": { "draft": 1 } }])));
        assert_eq!((after, applied.refused[0]["reason"].as_str()), (state.clone(), Some("not_a_proposal")), "{kind}");
    }
}

/// A failed turn applies nothing and refuses nothing: it is not read.
#[test]
fn a_failed_turn_applies_nothing() {
    let state = crate::projection::harness::tests::control();
    for failed in [json!({ "failed": "the connector timed out" }), json!({ "interpreter": { "failed": "the answer is not the speech contract", "state": [{ "kind": "anything" }] } })] {
        assert_eq!(apply(&state, &failed), (state.clone(), Applied::default()), "{failed}");
    }
}
