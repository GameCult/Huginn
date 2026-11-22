//! Her side of the conversation (map 16.24.1, K26), read from her turn records.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;

const MINDS: &str = "#minds:gamecult.org";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-21T15:00:00Z").unwrap().with_timezone(&Utc)
}

fn her() -> Forms {
    Forms { subj: "he", cap_subj: "He", obj: "him", poss: "his", be: "is", has: "has", s: "s" }
}

/// One turn record of his, `minutes` before now, in `room`: the lines that went out, additions, and reads.
fn turn(minutes: i64, room: &str, said: &[(&str, &str, Option<&str>)], reads: Value, amended: Value, edited: Value) -> Value {
    let at = (now() - Duration::minutes(minutes)).timestamp_millis();
    let lines: Vec<Value> = said.iter().map(|(_, text, reply)| json!({ "room": room, "text": text, "in_reply_to": reply.map(|who| json!({ "who": who })) })).collect();
    let posted: Vec<Value> = said.iter().map(|(event, text, _)| json!({ "event": event, "room": room, "text": text })).collect();
    json!({ "interpreter": { "at_ms": at, "room": room, "said": lines, "reads": reads, "amended": amended }, "posted": posted, "edited": edited })
}

fn read(target: &str, text: &str) -> Value {
    json!({ "ok": true, "request": { "kind": "repo", "target": target }, "what": format!("{target} on the forge"), "text": text })
}

#[test]
fn k26_her_side_of_the_conversation_is_her_lines_and_her_reads_while_it_lasts() {
    let records = vec![
        turn(200, MINDS, &[("e0", "LONG-AGO line, before the pause.", None)], json!([]), json!([]), json!([])),
        turn(50, MINDS, &[("e1", "The knee bends first, I think.", Some("Meta"))], json!([read("GameCult/Bifrost", "OLD Bifrost list")]), json!([]), json!([])),
        turn(30, "#general:gamecult.org", &[("g1", "OTHER-ROOM line.", None)], json!([]), json!([]), json!([])),
        turn(25, MINDS, &[], json!([read("GameCult/Bifrost", "NEW Bifrost list"), read("GameCult/Lodur#12", "Reflex: the knee bends first.")]), json!([{ "event": "e1", "added": "Checked: it does." }]), json!([{ "event": "e1", "refusal": null }])),
    ];
    let exchange = exchange_of(&records, MINDS, now(), her());
    let view = render(&exchange, her(), 3000, now());
    assert_eq!(view, "What he has said and read in this conversation:\n- about an hour ago, replying to Meta: \"The knee bends first, I think.\" (he added: \"Checked: it does.\")\nHe read GameCult/Bifrost on the forge (about half an hour ago):\n````\nNEW Bifrost list\n````\nHe read GameCult/Lodur#12 on the forge (about half an hour ago):\n````\nReflex: the knee bends first.\n````");
    assert!(!view.contains("LONG-AGO") && !view.contains("OTHER-ROOM") && !view.contains("OLD Bifrost"), "past the pause, another room, and an older result of the same read are not shown");
    let keys: Vec<&str> = exchange.tried.iter().map(|tried| tried.key.as_str()).collect();
    assert_eq!(keys, ["repo:gamecult/bifrost", "repo:gamecult/lodur#12"], "every read made, once, by its normal form");
    // A pause of more than the window since her last turn: a fresh conversation.
    assert!(exchange_of(&records, MINDS, now() + Duration::minutes(EXCHANGE_MINUTES), her()).lines.is_empty());
}

#[test]
fn k26_past_its_budget_the_window_shrinks_and_nothing_is_counted() {
    let records = vec![
        turn(40, MINDS, &[("e1", "FIRST line of mine, the oldest one here.", None)], json!([]), json!([]), json!([])),
        turn(20, MINDS, &[("e2", "SECOND line of mine.", None)], json!([]), json!([]), json!([])),
    ];
    let exchange = exchange_of(&records, MINDS, now(), her());
    let view = render(&exchange, her(), 140, now());
    assert_eq!(view, "What he has said and read in this conversation since about half an hour ago:\n- about half an hour ago: \"SECOND line of mine.\"");
    assert!(render(&exchange, her(), 20, now()).is_empty(), "not even the newest fits: none");
}

/// Soul's R7: a read that came back not-found is in the conversation's record too, so it is never made again; one that
/// failed otherwise (private, too large, broken) is not.
#[test]
fn r7_a_not_found_read_is_remembered_and_a_broken_one_is_not() {
    let missing = json!({ "ok": false, "failure": "not_found", "request": { "kind": "repo", "target": "GameCult/Bifrost?q=Consent  Receipt" }, "what": "a search" });
    let broken = json!({ "ok": false, "failure": "failed", "request": { "kind": "repo", "target": "GameCult/Lodur" }, "what": "GameCult/Lodur on the forge" });
    let exchange = exchange_of(&[turn(10, MINDS, &[], json!([missing, broken]), json!([]), json!([]))], MINDS, now(), her());
    assert_eq!(exchange.tried, [Tried { key: "repo:gamecult/bifrost?q=consent receipt".into(), found: false, what: "a search".into(), at: exchange.tried[0].at }]);
}

/// Soul's R8: the reads refused in the conversation are carried, once each, as `kind target (why)`.
#[test]
fn r8_the_conversation_carries_its_refused_reads() {
    let mut record = turn(10, MINDS, &[], json!([]), json!([]), json!([]));
    record["interpreter"]["read_refused"] = json!([{ "read": { "kind": "repo", "target": "GameCult/Bifrost?q=Merge pages and notices" }, "why": "search_words_not_in_her_thought" }]);
    let exchange = exchange_of(&[record.clone(), record], MINDS, now(), her());
    assert_eq!(exchange.refused, ["repo GameCult/Bifrost?q=Merge pages and notices (search_words_not_in_her_thought)"]);
}

/// Soul's R9: a cap's refusal is temporary. A search found #85, the cap stopped the open, and the conversation neither
/// lists that refusal nor counts #85 as read, so the next wake opens it; a rule's refusal stays listed.
#[test]
fn r9_a_cap_refusal_is_not_carried_and_the_next_wake_may_read_it() {
    let found = json!({ "ok": true, "request": { "kind": "repo", "target": "GameCult/Bifrost?q=passkeys" }, "what": "a search", "text": "- #85 Passkeys" });
    let mut record = turn(10, MINDS, &[], json!([found]), json!([]), json!([]));
    record["interpreter"]["read_refused"] = json!([
        { "read": { "kind": "repo", "target": "GameCult/Bifrost#85" }, "why": "prose_words", "what": "GameCult/Bifrost#85 on the forge" },
        { "read": { "kind": "repo", "target": "GameCult/Bifrost#d3" }, "why": "malformed_target" },
    ]);
    let exchange = exchange_of(&[record], MINDS, now(), her());
    assert_eq!(exchange.refused, ["repo GameCult/Bifrost#d3 (malformed_target)"]);
    assert!(!exchange.tried.iter().any(|tried| tried.key == ReadRequest::Repo("GameCult/Bifrost#85".into()).normal()), "{:?}", exchange.tried);
}
