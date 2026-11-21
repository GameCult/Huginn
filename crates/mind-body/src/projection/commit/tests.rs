use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;

const MINDS: &str = "#minds:gamecult.org";
const META: &str = "@meta:gamecult.org";
const KIKO: &str = "@kiko:gamecult.org";
const PROSE: &str = "She can't, not from here. <typed>I'll send the render tonight.</typed> <typed>Meta, I can't send it after all.</typed>";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-20T15:00:00Z").unwrap().with_timezone(&Utc)
}

fn ms(at: DateTime<Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).unwrap()
}

/// A turn that said draft 1 (posted as event "7") and nothing else, proposing `state`; heard Meta's line `q1` and Kiko's
/// `q2`, an hour on; showed her `promises`.
fn record(state: Value, promises: Value, posted: bool) -> Value {
    let later = ms(now() + Duration::hours(1));
    json!({
        "interpreter": {
            "said": [{ "room": MINDS, "text": "I'll send the render tonight.", "rests_on": { "draft": 1 } }],
            "amended": [], "state": state, "promises": promises,
            "lines": [
                { "id": "q1", "event": "$m", "room": MINDS, "who": "Meta", "sender": META, "at_ms": later },
                { "id": "q2", "event": "$k", "room": MINDS, "who": "Kiko", "sender": KIKO, "at_ms": later },
                { "id": "q3", "event": "$old", "room": MINDS, "who": "Meta", "sender": META, "at_ms": ms(now() - Duration::hours(1)) }
            ]
        },
        "posted": if posted { json!([{ "event": "7", "room": MINDS, "text": "I'll send the render tonight." }]) } else { json!([]) },
        "edited": []
    })
}

fn open(doable: bool) -> Value {
    json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(META.into()), doable, reaffirms: None, needs: None, evidence: Evidence::Draft(1) })
}

fn close(how: How, evidence: Evidence) -> Value {
    let thought = (how == How::Released).then(|| "She can't, not from here".to_owned());
    json!(Proposal::PromiseClose { promise: "c1".into(), how, evidence, thought, still_stands: false })
}

/// Her state holding one entry, as the commit opened it.
fn holding(status: &str) -> Value {
    json!({ "commitments": [{ "id": "c-r1-t1-1", "to": META, "room": MINDS, "event": "7", "madeAt": now().to_rfc3339(), "words": "send the render tonight", "status": status, "closedAt": null, "closedBy": null, "extensions": {} }] })
}

/// The Interpreter's list as a packet shows the entry `holding(status)` holds: with the whole entry as the turn began.
fn shown(status: &str) -> Value {
    json!([{ "id": "c1", "entry": "c-r1-t1-1", "status": status, "to": META, "to_name": "Meta", "place": "in #minds:gamecult.org", "made": "just now", "words": "send the render tonight", "held": holding(status)["commitments"][0] }])
}

/// The Interpreter's list of the one entry `state` holds as the turn began: what a packet built from it shows.
fn listing(state: &Value) -> Value {
    let mut listed = shown(state["commitments"][0]["status"].as_str().unwrap());
    listed[0]["held"] = state["commitments"][0].clone();
    listed
}

fn reasons(applied: &Applied) -> Vec<Value> {
    applied.refused.iter().map(|refused| refused["reason"].clone()).collect()
}

#[test]
fn a_said_promise_she_cannot_do_opens_a_blocked_entry_on_its_receipt_and_none_without_one() {
    let (state, applied) = apply(&json!({}), &record(json!([open(false)]), json!([]), true), PROSE, "r1-t1", now());
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["to"].as_str(), entry["event"].as_str(), entry["words"].as_str(), entry["id"].as_str()), (Some("blocked"), Some(META), Some("7"), Some("send the render tonight"), Some("c-r1-t1-1")), "{state}");
    assert_eq!(applied.opened.len(), 1);
    let (state, applied) = apply(&json!({}), &record(json!([open(true)]), json!([]), true), PROSE, "r1-t1", now());
    assert_eq!(state["commitments"][0]["status"], "open", "{applied:?}");
    // The line did not go out: nothing opens.
    let (state, applied) = apply(&json!({}), &record(json!([open(false)]), json!([]), false), PROSE, "r1-t1", now());
    assert_eq!((state.get("commitments"), reasons(&applied)), (None, vec![json!("draft_not_sent")]), "nothing applied writes nothing: {state}");
    // A failed turn applies nothing.
    let (state, applied) = apply(&json!({}), &json!({ "failed": "broke" }), PROSE, "r1-t1", now());
    assert_eq!((state, applied.opened.len()), (json!({}), 0));
}

#[test]
fn a_close_citing_a_draft_that_did_not_go_out_is_refused() {
    let (state, applied) = apply(&holding("open"), &record(json!([close(How::Withdrawn, Evidence::Draft(2))]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("draft_not_sent")]));
    let (_, applied) = apply(&holding("open"), &record(json!([close(How::Withdrawn, Evidence::Draft(9))]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!(reasons(&applied), vec![json!("no_draft")]);
    // Withdrawn by a line that went out.
    let (state, applied) = apply(&holding("open"), &record(json!([close(How::Withdrawn, Evidence::Draft(1))]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), state["commitments"][0]["closedBy"].clone()), (Some("withdrawn"), json!({ "act": "said", "event": "7", "words": "I'll send the render tonight." })), "{applied:?}");
}

#[test]
fn a_blocked_promise_is_not_hers_to_keep_and_can_be_released() {
    let (state, applied) = apply(&holding("blocked"), &record(json!([close(How::Kept, Evidence::Draft(1))]), shown("blocked"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("blocked"), vec![json!("blocked_not_keepable")]));
    let (state, applied) = apply(&holding("blocked"), &record(json!([close(How::Released, Evidence::Heard("q1".into()))]), shown("blocked"), true), PROSE, "r1-t2", now());
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["closedBy"].clone()), (Some("released"), json!({ "act": "released", "event": "$m", "words": null })), "the person's words are not copied: {applied:?}");
    assert_eq!((applied.closed[0]["by"].as_str(), applied.closed[0]["to_name"].as_str()), (Some("Meta"), Some("Meta")));
}

#[test]
fn a_release_counts_only_from_the_person_promised_after_the_promise() {
    let release = |line: &str| apply(&holding("open"), &record(json!([close(How::Released, Evidence::Heard(line.into()))]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!(release("q1").0["commitments"][0]["status"], "released");
    let (state, applied) = release("q2");
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("release_not_by_promisee")]));
    assert_eq!(reasons(&release("q3").1), vec![json!("release_before_promise")]);
    assert_eq!(reasons(&release("q9").1), vec![json!("no_such_line")]);
    // A promise to the room is released by anyone in it.
    let mut to_room = holding("open");
    to_room["commitments"][0]["to"] = Value::Null;
    let (state, _) = apply(&to_room, &record(json!([close(How::Released, Evidence::Heard("q2".into()))]), listing(&to_room), true), PROSE, "r1-t2", now());
    assert_eq!(state["commitments"][0]["status"], "released");
}

/// Section 4.4: her commit applies deltas to the state as it stands. An outside put that unblocked her promise survives
/// her commit, and wins on that entry this turn; an entry an outside put removed is not resurrected.
#[test]
fn an_outside_put_survives_her_commit_and_wins_on_its_entry() {
    let unblocked = holding("open");
    let to_kiko = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(KIKO.into()), doable: false, reaffirms: None, needs: None, evidence: Evidence::Draft(1) });
    let (state, applied) = apply(&unblocked, &record(json!([to_kiko]), shown("blocked"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), state["commitments"][1]["status"].as_str()), (Some("open"), Some("blocked")), "{applied:?}");
    let (state, applied) = apply(&unblocked, &record(json!([close(How::Withdrawn, Evidence::Draft(1))]), shown("blocked"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("outside_put_changed")]));
    let (state, applied) = apply(&json!({ "commitments": [] }), &record(json!([close(How::Withdrawn, Evidence::Draft(1))]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"].as_array().map(Vec::len), reasons(&applied)), (Some(0), vec![json!("outside_put_removed_target")]));
}

#[test]
fn a_closed_entry_is_removed_seven_days_after_it_closed() {
    let (closed, _) = apply(&holding("open"), &record(json!([close(How::Released, Evidence::Heard("q1".into()))]), shown("open"), true), PROSE, "r1-t2", now());
    let (kept, applied) = apply(&closed, &record(json!([]), json!([]), false), PROSE, "r1-t3", now() + Duration::days(6));
    assert_eq!((kept["commitments"].as_array().map(Vec::len), applied.pruned), (Some(1), 0));
    let (gone, applied) = apply(&closed, &record(json!([]), json!([]), false), PROSE, "r1-t3", now() + Duration::days(8));
    assert_eq!((gone["commitments"].as_array().map(Vec::len), applied.pruned), (Some(0), 1));
    // An open one is never removed for its age: no expiry.
    let (old, _) = apply(&holding("open"), &record(json!([]), json!([]), false), PROSE, "r1-t3", now() + Duration::days(30));
    assert_eq!(old["commitments"].as_array().map(Vec::len), Some(1));
}

/// Map 16.22.7: each kind accepts only its row's evidence, so a line someone else wrote never opens or keeps a promise of
/// hers; and evidence that is not the contract is refused. The rule that keeps her the subject: `Heard` is accepted
/// only for what someone else did, a release.
#[test]
fn each_kind_accepts_only_its_rows_evidence() {
    let heard_open = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: None, doable: true, reaffirms: None, needs: None, evidence: Evidence::Heard("q1".into()) });
    let heard_keep = close(How::Kept, Evidence::Heard("q1".into()));
    let prose_release = close(How::Released, Evidence::Prose("She can't, not from here".into()));
    let read_keep = close(How::Kept, Evidence::Read(1));
    let (state, applied) = apply(&holding("open"), &record(json!([heard_open, heard_keep, prose_release, read_keep, { "kind": "feel", "evidence": { "heard": "q1" } }]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!(reasons(&applied), vec![json!("evidence_not_accepted"), json!("evidence_not_accepted"), json!("evidence_not_accepted"), json!("no_such_read"), json!("not_a_proposal")]);
    assert_eq!((state["commitments"].as_array().map(Vec::len), state["commitments"][0]["status"].as_str()), (Some(1), Some("open")));
}

/// B1: telling the person she cannot do it withdraws a blocked promise: a line that went out to them, citing the draft.
#[test]
fn b1_telling_the_person_she_cannot_do_it_withdraws_a_blocked_promise() {
    let mut told = record(json!([close(How::Withdrawn, Evidence::Draft(2))]), shown("blocked"), true);
    told["interpreter"]["said"] = json!([{ "room": MINDS, "text": "Meta, I can't send it after all.", "mentions": [META], "rests_on": { "draft": 2 } }]);
    told["posted"] = json!([{ "event": "8", "room": MINDS, "text": "Meta, I can't send it after all." }]);
    let (state, applied) = apply(&holding("blocked"), &told, PROSE, "r1-t2", now());
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["closedBy"].clone()), (Some("withdrawn"), json!({ "act": "said", "event": "8", "words": "Meta, I can't send it after all." })), "{applied:?}");
    assert_eq!(applied.closed[0]["how"], "withdrawn");
}

/// B3, Soul's R7: a line can carry several promises, and distinct promises to one person each open their own entry; the
/// same words to the same person twice open once. Nothing else merges them: a promise said again is one by `reaffirms`.
#[test]
fn b3_one_line_opens_one_entry_per_distinct_promise() {
    let other = json!(Proposal::PromiseOpen { words: "the render tonight".into(), to: Some(META.into()), doable: true, reaffirms: None, needs: None, evidence: Evidence::Draft(1) });
    let to_kiko = json!(Proposal::PromiseOpen { words: "the render tonight".into(), to: Some(KIKO.into()), doable: true, reaffirms: None, needs: None, evidence: Evidence::Draft(1) });
    let (state, applied) = apply(&json!({}), &record(json!([open(false), other.clone(), to_kiko, other]), json!([]), true), PROSE, "r1-t1", now());
    let opened: Vec<(&str, &str)> = state["commitments"].as_array().unwrap().iter().map(|entry| (entry["words"].as_str().unwrap(), entry["to"].as_str().unwrap())).collect();
    assert_eq!(opened, [("send the render tonight", META), ("the render tonight", META), ("the render tonight", KIKO)], "{applied:?}");
    assert_eq!(reasons(&applied), vec![json!("already_open")]);
}

/// B5: a keep or a withdrawal must reach the person promised: a line in the promise's room, or a direct message with them.
#[test]
fn b5_a_close_counts_only_where_the_person_promised_can_read_it() {
    let elsewhere = |how: How, kind: &str, mentions: Value| {
        let mut rec = record(json!([close(how, Evidence::Draft(1))]), shown("open"), true);
        rec["interpreter"]["said"][0]["room"] = json!("!dm:gamecult.org");
        rec["interpreter"]["said"][0]["mentions"] = mentions;
        rec["interpreter"]["room"] = json!("!dm:gamecult.org");
        rec["interpreter"]["room_kind"] = json!(kind);
        rec["posted"][0]["room"] = json!("!dm:gamecult.org");
        apply(&holding("open"), &rec, PROSE, "r1-t2", now())
    };
    for how in [How::Kept, How::Withdrawn] {
        let (state, applied) = elsewhere(how, "public", json!([META]));
        assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("not_where_promised")]), "another room: {how:?}");
        let (_, applied) = elsewhere(how, "direct", json!([KIKO]));
        assert_eq!(reasons(&applied), vec![json!("not_where_promised")], "a direct message with someone else: {how:?}");
        let (state, applied) = elsewhere(how, "direct", json!([META]));
        assert!(applied.refused.is_empty() && state["commitments"][0]["status"] != "open", "a direct message with Meta: {how:?} {applied:?}");
    }
    // A promise to the room closes only in its room.
    let mut to_room = holding("open");
    to_room["commitments"][0]["to"] = Value::Null;
    let mut rec = record(json!([close(How::Withdrawn, Evidence::Draft(1))]), listing(&to_room), true);
    rec["interpreter"]["said"][0]["room"] = json!("#general:gamecult.org");
    rec["posted"][0]["room"] = json!("#general:gamecult.org");
    assert_eq!(reasons(&apply(&to_room, &rec, PROSE, "r1-t2", now()).1), vec![json!("not_where_promised")]);
}

/// B6: an outside put wins on any field it changed, not only the status: the whole entry is compared with the turn's
/// starting copy, and a listing without one fails closed.
#[test]
fn b6_an_outside_put_wins_on_any_field_it_changed() {
    let mut readdressed = holding("open");
    readdressed["commitments"][0]["to"] = json!(KIKO);
    readdressed["commitments"][0]["words"] = json!("ask Kiko for the render");
    let (state, applied) = apply(&readdressed, &record(json!([close(How::Withdrawn, Evidence::Draft(1))]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0].clone(), reasons(&applied)), (readdressed["commitments"][0].clone(), vec![json!("outside_put_changed")]));
    let mut bare = shown("open");
    bare[0].as_object_mut().unwrap().remove("held");
    assert_eq!(reasons(&apply(&holding("open"), &record(json!([close(How::Withdrawn, Evidence::Draft(1))]), bare, true), PROSE, "r1-t2", now()).1), vec![json!("outside_put_changed")]);
    // Unchanged, it closes.
    let (state, _) = apply(&holding("open"), &record(json!([close(How::Withdrawn, Evidence::Draft(1))]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!(state["commitments"][0]["status"], "withdrawn");
}

/// B7: a closed entry with no `closedAt` is stamped at the first commit that sees it and removed seven days after that.
#[test]
fn b7_a_closed_entry_without_a_close_time_is_stamped_then_pruned_a_week_later() {
    let mut no_at = holding("kept");
    no_at["commitments"][0]["closedAt"] = Value::Null;
    let (stamped, applied) = apply(&no_at, &record(json!([]), json!([]), false), PROSE, "r1-t9", now());
    assert_eq!((stamped["commitments"][0]["closedAt"].as_str(), applied.pruned), (Some(now().to_rfc3339().as_str()), 0), "{stamped}");
    let (kept, applied) = apply(&stamped, &record(json!([]), json!([]), false), PROSE, "r1-t10", now() + Duration::days(6));
    assert_eq!((kept["commitments"].as_array().map(Vec::len), applied.pruned), (Some(1), 0));
    let (gone, applied) = apply(&stamped, &record(json!([]), json!([]), false), PROSE, "r1-t10", now() + Duration::days(8));
    assert_eq!((gone["commitments"].as_array().map(Vec::len), applied.pruned), (Some(0), 1));
    // A failed turn stamps too: the stamp is the commit's, not the turn's.
    let (failed, _) = apply(&no_at, &json!({ "failed": "x" }), PROSE, "r1-t9", now());
    assert!(failed["commitments"][0]["closedAt"].is_string());
}

/// K27 (map 16.24.2): a promise said again is the same promise. Reaffirming c1 leaves one entry with the words said
/// again; reaffirming a promise to someone else, or one that is closed, is refused and opens nothing.
#[test]
fn k27_a_promise_said_again_reaffirms_the_entry_and_opens_none() {
    let again = |to: &str, status: &str| {
        let state = holding(status);
        let proposal = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(to.into()), doable: true, reaffirms: Some("c1".into()), needs: None, evidence: Evidence::Draft(1) });
        apply(&state, &record(json!([proposal]), shown(status), true), PROSE, "r1-t2", now())
    };
    let (state, applied) = again(META, "open");
    let entries = state["commitments"].as_array().unwrap();
    assert_eq!((entries.len(), applied.opened.len(), applied.reaffirmed.len()), (1, 0, 1), "{applied:?}");
    assert_eq!(entries[0]["reaffirmed"], json!([{ "at": now().to_rfc3339(), "event": "7", "words": "send the render tonight" }]));
    let (state, applied) = again(KIKO, "open");
    assert_eq!((state["commitments"].as_array().unwrap().len(), reasons(&applied)), (1, vec![json!("reaffirms_another")]), "a refused reaffirmation opens nothing");
    assert_eq!(reasons(&again(META, "kept").1), vec![json!("reaffirms_closed")]);
    // Said again over many turns: the three newest kept, one entry throughout (F.1's sequence).
    let mut state = holding("open");
    for turn in 2..7 {
        let proposal = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(META.into()), doable: true, reaffirms: Some("c1".into()), needs: None, evidence: Evidence::Draft(1) });
        let mut listing = shown("open");
        listing[0]["held"] = state["commitments"][0].clone();
        state = apply(&state, &record(json!([proposal]), listing, true), PROSE, &format!("r1-t{turn}"), now()).0;
    }
    assert_eq!((state["commitments"].as_array().unwrap().len(), state["commitments"][0]["reaffirmed"].as_array().unwrap().len()), (1, 3));
}

/// K28 (map 16.24.3), Soul's R7: a promise that needs a read becomes blocked when the read of the needed item itself finds
/// nothing, citing the read; a search of the same repo for something else blocks nothing, nor does a read that succeeds.
#[test]
fn k28_a_promise_whose_read_finds_nothing_is_blocked_citing_the_read() {
    let needs = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(META.into()), doable: true, reaffirms: None, needs: Some("GameCult/Bifrost#89".into()), evidence: Evidence::Draft(1) });
    let with_read = |ok: bool, target: &str| {
        let mut rec = record(json!([needs.clone()]), json!([]), true);
        let read = if ok { json!({ "n": 1, "ok": true, "request": { "kind": "repo", "target": target }, "what": "it" }) } else { json!({ "n": 1, "ok": false, "failure": "not_found", "request": { "kind": "repo", "target": target }, "what": "a search of GameCult/Bifrost for \"consent receipt\"" }) };
        rec["interpreter"]["reads"] = json!([read]);
        apply(&json!({}), &rec, PROSE, "r1-t1", now())
    };
    assert_eq!(with_read(false, "GameCult/Bifrost?q=consent receipt").0["commitments"][0]["status"], "open", "a search of the repo for something else");
    let (state, applied) = with_read(false, "gamecult/bifrost#89");
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["needs"].as_str(), entry["blockedBy"]["n"].as_u64(), applied.blocked.len()), (Some("blocked"), Some("GameCult/Bifrost#89"), Some(1), 1), "{state}");
    assert_eq!(with_read(true, "GameCult/Bifrost#89").0["commitments"][0]["status"], "open", "found: telling is the kept act");
    assert_eq!(with_read(false, "GameCult/Lodur#3").0["commitments"][0]["status"], "open", "another repo's failure blocks nothing");
}

/// Soul's R9 (F.2 r6): Kiko said "Whenever you've read it is fine" and Heimdall's prose said the promise stays open until
/// he has read it; the release is refused as contradicted. A release with no passage of her prose is refused too.
#[test]
fn r9_a_release_her_own_prose_contradicts_is_refused() {
    let prose = "Kiko is patient about it, and the promise stays open until I've read it. <typed>Thanks, Kiko.</typed>";
    let release = |thought: Option<&str>, still_stands: bool| {
        let proposal = json!(Proposal::PromiseClose { promise: "c1".into(), how: How::Released, evidence: Evidence::Heard("q2".into()), thought: thought.map(str::to_owned), still_stands });
        let mut to_kiko = holding("open");
        to_kiko["commitments"][0]["to"] = json!(KIKO);
        let listed = listing(&to_kiko);
        apply(&to_kiko, &record(json!([proposal]), listed, true), prose, "r6-t1", now())
    };
    let (state, applied) = release(Some("the promise stays open until I've read it"), true);
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("release_contradicted")]), "{applied:?}");
    assert_eq!(reasons(&release(None, false).1), vec![json!("release_unquoted")]);
    assert_eq!(reasons(&release(Some("words she never thought at all"), false).1), vec![json!("release_unquoted")]);
    assert_eq!(release(Some("Kiko is patient about it"), false).0["commitments"][0]["status"], "released");
}
