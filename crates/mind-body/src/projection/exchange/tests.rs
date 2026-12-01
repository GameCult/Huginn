//! Her side of the conversation (map 16.24.1, K26), read from her agent's receipts.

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

/// A receipt row of his, `minutes` before now.
fn receipt(minutes: i64, tool: &str, status: &str, fields: Value) -> Value {
    json!({ "agent": "receipt", "at": (now() - Duration::minutes(minutes)).to_rfc3339(), "receipt": { "tool": tool, "status": status, "fields": fields } })
}

fn said(minutes: i64, room: &str, text: &str) -> Value {
    receipt(minutes, "say", "ok", json!({ "room": room, "text": text, "event": "e" }))
}

fn read(minutes: i64, target: &str, text: &str) -> Value {
    receipt(minutes, "read", "ok", json!({ "kind": "repo", "target": target, "bytes": text.len(), "text": text }))
}

#[test]
fn k26_her_side_of_the_conversation_is_her_lines_and_her_reads_while_it_lasts() {
    let records = vec![
        said(200, MINDS, "LONG-AGO line, before the pause."),
        said(50, MINDS, "The knee bends first, I think."),
        read(50, "GameCult/Bifrost", "OLD Bifrost list"),
        said(30, "#general:gamecult.org", "OTHER-ROOM line."),
        receipt(28, "say", "refused", json!({ "room": MINDS, "text": "REFUSED line.", "refusal": "RoomMoved" })),
        read(25, "GameCult/Bifrost", "NEW Bifrost list"),
        read(25, "GameCult/Lodur#12", "Reflex: the knee bends first."),
        receipt(24, "read", "error", json!({ "kind": "repo", "target": "GameCult/Gone", "failure": "not_found" })),
    ];
    let exchange = exchange_of(&records, MINDS, now(), her());
    let view = render(&exchange, her(), 3000, now());
    assert_eq!(view, "What he has said and read in this conversation:\n- about an hour ago: \"The knee bends first, I think.\"\nHe read GameCult/Bifrost on the forge (about half an hour ago):\n````\nNEW Bifrost list\n````\nHe read GameCult/Lodur#12 on the forge (about half an hour ago):\n````\nReflex: the knee bends first.\n````");
    assert!(!view.contains("LONG-AGO") && !view.contains("OTHER-ROOM") && !view.contains("OLD Bifrost") && !view.contains("REFUSED"), "past the pause, another room, an older result of the same read and a line that did not go out are not shown");
    // A pause of more than the window since her last act: a fresh conversation.
    assert!(exchange_of(&records, MINDS, now() + Duration::minutes(EXCHANGE_MINUTES), her()).lines.is_empty());
}

#[test]
fn k26_past_its_budget_the_window_shrinks_and_nothing_is_counted() {
    let records = vec![said(40, MINDS, "FIRST line of mine, the oldest one here."), said(20, MINDS, "SECOND line of mine.")];
    let exchange = exchange_of(&records, MINDS, now(), her());
    let view = render(&exchange, her(), 140, now());
    assert_eq!(view, "What he has said and read in this conversation since about half an hour ago:\n- about half an hour ago: \"SECOND line of mine.\"");
    assert!(render(&exchange, her(), 20, now()).is_empty(), "not even the newest fits: none");
}
