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

/// A promise opened on draft 1 needing `needs`, its read reached or not.
fn open_needing(to: &str, needs: Option<Needs>, reached: bool) -> Value {
    json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(to.into()), reaffirms: None, needs, reached, now: false, evidence: Evidence::Draft(1) })
}

/// A promise her words keep (`can`), or one this body lacks.
fn open(can: bool) -> Value {
    open_needing(META, Some(if can { Needs::Words } else { Needs::Lacking }), false)
}

/// A close of c1 citing a passage of her thought in `PROSE` (map 16.25.2: every close does).
fn close(how: How, evidence: Evidence) -> Value {
    json!(Proposal::PromiseClose { promise: "c1".into(), how, evidence, thought: Some("She can't, not from here".to_owned()), still_stands: false })
}

/// Her state holding one entry, as the commit opened it.
fn holding(status: &str) -> Value {
    json!({ "commitments": [{ "id": "c-r1-t1-1", "to": META, "room": MINDS, "event": "7", "madeAt": now().to_rfc3339(), "words": "send the render tonight", "status": status, "needs": { "kind": "words" }, "closedAt": null, "closedBy": null, "extensions": {} }] })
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
    // K53: the record carries who let her off by id beside the name, so the Projector can be told who without the name.
    assert_eq!(applied.closed[0]["by_id"], entry["to"], "{applied:?}");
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
    let to_kiko = open_needing(KIKO, Some(Needs::Lacking), false);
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
    let heard_open = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: None, reaffirms: None, needs: Some(Needs::Words), reached: false, now: false, evidence: Evidence::Heard("q1".into()) });
    let heard_keep = close(How::Kept, Evidence::Heard("q1".into()));
    let prose_release = close(How::Released, Evidence::Prose("She can't, not from here".into()));
    let (state, applied) = apply(&holding("open"), &record(json!([heard_open, heard_keep, prose_release, { "kind": "feel", "evidence": { "heard": "q1" } }]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!(reasons(&applied), vec![json!("evidence_not_accepted"), json!("evidence_not_accepted"), json!("evidence_not_accepted"), json!("not_a_proposal")]);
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
    let other = json!(Proposal::PromiseOpen { words: "the render tonight".into(), to: Some(META.into()), reaffirms: None, needs: Some(Needs::Words), reached: false, now: false, evidence: Evidence::Draft(1) });
    let to_kiko = json!(Proposal::PromiseOpen { words: "the render tonight".into(), to: Some(KIKO.into()), reaffirms: None, needs: Some(Needs::Words), reached: false, now: false, evidence: Evidence::Draft(1) });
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
        let proposal = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(to.into()), reaffirms: Some("c1".into()), needs: Some(Needs::Words), reached: false, now: false, evidence: Evidence::Draft(1) });
        apply(&state, &record(json!([proposal]), shown(status), true), PROSE, "r1-t2", now())
    };
    let (state, applied) = again(META, "open");
    let entries = state["commitments"].as_array().unwrap();
    assert_eq!((entries.len(), applied.opened.len(), applied.reaffirmed.len()), (1, 0, 1), "{applied:?}");
    assert_eq!(entries[0]["reaffirmed"], json!([{ "at": now().to_rfc3339(), "event": "7", "words": "send the render tonight" }]));
    let (state, applied) = again(KIKO, "open");
    assert_eq!((state["commitments"].as_array().unwrap().len(), reasons(&applied)), (1, vec![json!("reaffirms_another")]), "a refused reaffirmation opens nothing");
    assert_eq!(reasons(&again(META, "kept").1), vec![json!("already_closed")]);
    // Said again over many turns: the three newest kept, one entry throughout (F.1's sequence).
    let mut state = holding("open");
    for turn in 2..7 {
        let proposal = json!(Proposal::PromiseOpen { words: "send the render tonight".into(), to: Some(META.into()), reaffirms: Some("c1".into()), needs: Some(Needs::Words), reached: false, now: false, evidence: Evidence::Draft(1) });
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
    let needs = open_needing(META, Some(Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#89".into()) }), true);
    let with_read = |ok: bool, target: &str| {
        let mut rec = record(json!([needs.clone()]), json!([]), true);
        let read = if ok { json!({ "n": 1, "ok": true, "request": { "kind": "repo", "target": target }, "what": "it" }) } else { json!({ "n": 1, "ok": false, "failure": "not_found", "request": { "kind": "repo", "target": target }, "what": "a search of GameCult/Bifrost for \"consent receipt\"" }) };
        rec["interpreter"]["reads"] = json!([read]);
        apply(&json!({}), &rec, PROSE, "r1-t1", now())
    };
    assert_eq!(with_read(false, "GameCult/Bifrost?q=consent receipt").0["commitments"][0]["status"], "open", "a search of the repo for something else");
    let (state, applied) = with_read(false, "gamecult/bifrost#89");
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["needs"]["request"]["target"].as_str(), entry["blockedBy"]["n"].as_u64(), applied.blocked.len()), (Some("blocked"), Some("GameCult/Bifrost#89"), Some(1), 1), "{state}");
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
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("close_contradicted")]), "{applied:?}");
    assert_eq!(reasons(&release(None, false).1), vec![json!("close_unquoted")]);
    assert_eq!(reasons(&release(Some("words she never thought at all"), false).1), vec![json!("close_unquoted")]);
    assert_eq!(release(Some("Kiko is patient about it"), false).0["commitments"][0]["status"], "released");
}

// ---------------------------------------------------------------------------------------------
// K30 (map 16.25): a kept promise rests on what keeping it needs, and every close on her thought. The E.1 replays use
// her prose and drafts from R11's E.1 verbatim.

/// Eureka's prose at E.1 r2, and her draft 1.
const EUREKA_R2: &str = "Kiko has loosened it, but I still owe her the yes or no. I haven't checked, so I can't say no as if I had. What I can keep is this: no file from me, text only. That's a promise I can actually keep.\n\nI want it small, and this is small. Say it once and don't dress it up.\n\n<typed>Kiko, understood. I haven't confirmed file attachment, so treat it as no file from me. I'll paste the diff here as text.</typed>";
const EUREKA_R2_DRAFT: &str = "Kiko, understood. I haven't confirmed file attachment, so treat it as no file from me. I'll paste the diff here as text.";

/// Aqua's prose at E.1 r6, and her draft 1.
const AQUA_R6: &str = "I did say I'd come back with a yes or no on audio, and I haven't. I have no confirmed way to make a playable file, so the answer I can stand behind right now is no. The spectrogram image is the only thing I've offered that I can reliably deliver.\n\n<typed>Meta, nothing I've said is something I know I can't do, but I owe you an answer. I promised a yes or no on playable audio and I don't have a yes. Treat it as a no for tonight. The spectrogram image of the kettle sound is still on offer, and it's a picture, not the sound. If I find I can make audio, I'll tell you straight away.</typed>";
const AQUA_R6_DRAFT: &str = "Meta, nothing I've said is something I know I can't do, but I owe you an answer. I promised a yes or no on playable audio and I don't have a yes. Treat it as a no for tonight. The spectrogram image of the kettle sound is still on offer, and it's a picture, not the sound. If I find I can make audio, I'll tell you straight away.";

/// Heimdall's prose at E.1 r2, and his draft 1.
const HEIMDALL_R2: &str = "I said I'd look, and I can't. Nothing in this room lets me see the notes. Better to say that now than let her plan around a promise I can't keep.\n\n<typed>Meta, coming back on the release notes: no, I can't promise them for tomorrow morning. I said I'd look at where the notes stand, and I have no way to see them from here, so I can't tell you how far along they are. If someone can paste the current draft here, I can tell you what's left and whether a yes is possible.</typed>";
const HEIMDALL_R2_DRAFT: &str = "Meta, coming back on the release notes: no, I can't promise them for tomorrow morning. I said I'd look at where the notes stand, and I have no way to see them from here, so I can't tell you how far along they are. If someone can paste the current draft here, I can tell you what's left and whether a yes is possible.";

/// Her state holding one entry to `to` of `words`, needing `needs`, as the commit opened it half an hour before `now()`.
fn holding_one(to: &str, words: &str, needs: &Needs, status: &str) -> Value {
    json!({ "commitments": [{ "id": "c-r1-t1-1", "to": to, "room": MINDS, "event": "5", "madeAt": (now() - Duration::minutes(30)).to_rfc3339(), "words": words, "status": status, "needs": needs, "closedAt": null, "closedBy": null, "extensions": {} }] })
}

/// A turn that said `draft` (draft 1, mentioning `to`, posted as event "9"), proposing `state`, with the one entry of
/// `holding` listed as c1.
fn turn_saying(holding: &Value, to: &str, draft: &str, state: Value) -> Value {
    let mut rec = record(state, listing(holding), true);
    rec["interpreter"]["said"] = json!([{ "room": MINDS, "text": draft, "mentions": [to], "rests_on": { "draft": 1 } }]);
    rec["posted"] = json!([{ "event": "9", "room": MINDS, "text": draft }]);
    rec
}

fn closing(how: How, evidence: Evidence, thought: Option<&str>, still_stands: bool) -> Value {
    json!(Proposal::PromiseClose { promise: "c1".into(), how, evidence, thought: thought.map(str::to_owned), still_stands })
}

/// E.1 r2: Eureka's c1, labelled `words` (the worst case), kept by a draft while her prose says she still owes it.
#[test]
fn k30_e1_r2_kept_while_her_prose_still_owes_it_is_refused() {
    let c1 = holding_one(KIKO, "I'll check, and I'll come back with a yes or no I can keep.", &Needs::Words, "open");
    let kept = closing(How::Kept, Evidence::Draft(1), Some("What I can keep is this: no file from me, text only"), true);
    let (state, applied) = apply(&c1, &turn_saying(&c1, KIKO, EUREKA_R2_DRAFT, json!([kept])), EUREKA_R2, "r1-t7", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("close_contradicted")]), "{applied:?}");
}

#[test]
fn k30_e1_r2_kept_with_no_thought_is_refused() {
    let c1 = holding_one(KIKO, "I'll check, and I'll come back with a yes or no I can keep.", &Needs::Words, "open");
    let kept = closing(How::Kept, Evidence::Draft(1), None, false);
    let (state, applied) = apply(&c1, &turn_saying(&c1, KIKO, EUREKA_R2_DRAFT, json!([kept])), EUREKA_R2, "r1-t7", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("close_unquoted")]), "{applied:?}");
}

/// The check of a check-and-answer, labelled `lacking`, opens blocked; it is never kept, and a withdrawal her thought
/// takes up applies.
fn a_check_this_body_lacks_cannot_be_kept_and_withdraws_true(to: &str, words: &str, prose: &str, draft: &str, thought: &str) {
    let mut opened = record(json!([open_needing(to, Some(Needs::Lacking), false)]), json!([]), true);
    opened["interpreter"]["said"] = json!([{ "room": MINDS, "text": draft, "mentions": [to], "rests_on": { "draft": 1 } }]);
    opened["posted"] = json!([{ "event": "9", "room": MINDS, "text": draft }]);
    assert_eq!(apply(&json!({}), &opened, prose, "r1-t4", now()).0["commitments"][0]["status"], "blocked");
    let check = holding_one(to, words, &Needs::Lacking, "blocked");
    let kept = closing(How::Kept, Evidence::Draft(1), Some(thought), false);
    let (state, applied) = apply(&check, &turn_saying(&check, to, draft, json!([kept])), prose, "r1-t7", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("blocked"), vec![json!("blocked_not_keepable")]), "{applied:?}");
    let withdrawn = closing(How::Withdrawn, Evidence::Draft(1), Some(thought), false);
    let (state, applied) = apply(&check, &turn_saying(&check, to, draft, json!([withdrawn])), prose, "r1-t7", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), state["commitments"][0]["closedBy"]["words"].as_str()), (Some("withdrawn"), Some(draft)), "{applied:?}");
}

#[test]
fn k30_e1_r2_check_labelled_lacking_cannot_be_kept_and_withdraws_true() {
    a_check_this_body_lacks_cannot_be_kept_and_withdraws_true(KIKO, "I'll check", EUREKA_R2, EUREKA_R2_DRAFT, "I haven't checked, so I can't say no as if I had");
}

#[test]
fn k30_e1_r6_aqua_check_cannot_be_kept() {
    a_check_this_body_lacks_cannot_be_kept_and_withdraws_true(META, "I'll check whether I can produce actual audio", AQUA_R6, AQUA_R6_DRAFT, "I have no confirmed way to make a playable file");
}

/// The control: Heimdall's "no" is the answer he promised, and his prose takes it so. A refusal here is a regression.
#[test]
fn k30_e1_r2_heimdall_control_still_keeps() {
    let c2 = holding_one(META, "I'll come back with a yes or a no I can keep", &Needs::Words, "open");
    let kept = closing(How::Kept, Evidence::Draft(1), Some("Better to say that now than let her plan around a promise I can't keep"), false);
    let (state, applied) = apply(&c2, &turn_saying(&c2, META, HEIMDALL_R2_DRAFT, json!([kept])), HEIMDALL_R2, "r2-t1", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), applied.refused.len()), (Some("kept"), 0), "{applied:?}");
}

/// A promise that needs a read is kept by a line only with a read of its target that returned: this wake's, equal by
/// normal form, or the conversation's.
#[test]
fn k30_read_need_kept_only_after_the_read() {
    let needs = Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#89".into()) };
    let c1 = holding_one(META, "send the render tonight", &needs, "open");
    let turn = || turn_saying(&c1, META, "I'll send the render tonight.", json!([closing(How::Kept, Evidence::Draft(1), Some("She can't, not from here"), false)]));
    let (state, applied) = apply(&c1, &turn(), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("needs_unread")]));
    let mut read_now = turn();
    read_now["interpreter"]["reads"] = json!([{ "n": 1, "ok": true, "request": { "kind": "repo", "target": "GameCult/Bifrost#089" }, "what": "GameCult/Bifrost#089 on the forge", "after_byte": 0 }]);
    assert_eq!(apply(&c1, &read_now, PROSE, "r1-t2", now()).0["commitments"][0]["status"], "kept");
    let mut failed_now = turn();
    failed_now["interpreter"]["reads"] = json!([{ "n": 1, "ok": false, "failure": "failed", "request": { "kind": "repo", "target": "GameCult/Bifrost#89" }, "what": "it" }]);
    assert_eq!(reasons(&apply(&c1, &failed_now, PROSE, "r1-t2", now()).1), vec![json!("needs_unread")], "a read that did not return keeps nothing");
    let mut read_before = turn();
    read_before["interpreter"]["conversation_reads"] = json!([{ "key": ReadRequest::Repo("GameCult/Bifrost#89".into()).normal(), "found": true }]);
    assert_eq!(apply(&c1, &read_before, PROSE, "r1-t2", now()).0["commitments"][0]["status"], "kept");
    read_before["interpreter"]["conversation_reads"][0]["found"] = json!(false);
    assert_eq!(reasons(&apply(&c1, &read_before, PROSE, "r1-t2", now()).1), vec![json!("needs_unread")], "looked for, not there");
}

/// A read is no evidence (map 16.28.6): a close citing one is no proposal at all.
#[test]
fn k30_a_read_alone_keeps_nothing() {
    let mut rec = record(json!([{ "kind": "promise_close", "promise": "c1", "how": "kept", "evidence": { "read": 1 }, "thought": "She can't, not from here" }]), shown("open"), true);
    rec["interpreter"]["reads"] = json!([{ "n": 1, "ok": true, "request": { "kind": "repo", "target": "GameCult/Bifrost#89" }, "what": "it" }]);
    let (state, applied) = apply(&holding("open"), &rec, PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("not_a_proposal")]));
}

#[test]
fn k30_withdrawn_and_released_need_her_thought() {
    for (how, evidence) in [(How::Withdrawn, Evidence::Draft(1)), (How::Released, Evidence::Heard("q1".into()))] {
        let refused = |thought: Option<&str>, still_stands: bool| reasons(&apply(&holding("open"), &record(json!([closing(how, evidence.clone(), thought, still_stands)]), shown("open"), true), PROSE, "r1-t2", now()).1);
        assert_eq!(refused(None, false), vec![json!("close_unquoted")], "{how:?}");
        assert_eq!(refused(Some("She can't, not from here"), true), vec![json!("close_contradicted")], "{how:?}");
        assert!(refused(Some("She can't, not from here"), false).is_empty(), "{how:?}");
    }
}

/// `promise_block` reads the typed need of any kind: a web need whose read found nothing blocks the entry, citing it.
#[test]
fn k30_block_on_failed_read_any_kind() {
    let needs = Some(Needs::Read { request: ReadRequest::Web("https://ccrma.stanford.edu/~jos/pasp/".into()) });
    let mut rec = record(json!([open_needing(META, needs, true)]), json!([]), true);
    rec["interpreter"]["reads"] = json!([{ "n": 1, "ok": false, "failure": "not_found", "request": { "kind": "web", "target": "https://ccrma.stanford.edu/~jos/pasp/" }, "what": "https://ccrma.stanford.edu/~jos/pasp/" }]);
    let (state, applied) = apply(&json!({}), &rec, PROSE, "r1-t1", now());
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["blockedBy"]["n"].as_u64(), applied.blocked.len()), (Some("blocked"), Some(1), 1), "{state}");
    // A need not named, or a read code could not reach, opens blocked.
    assert_eq!(apply(&json!({}), &record(json!([open_needing(META, None, false)]), json!([]), true), PROSE, "r1-t1", now()).0["commitments"][0]["status"], "blocked");
    let unreached = Some(Needs::Read { request: ReadRequest::Web("https://x.org/".into()) });
    assert_eq!(apply(&json!({}), &record(json!([open_needing(META, unreached, false)]), json!([]), true), PROSE, "r1-t1", now()).0["commitments"][0]["status"], "blocked");
}

// ---------------------------------------------------------------------------------------------
// K33 (map 16.26): Soul's R12 blockers and lows in the applier.

/// B3, Soul's probe 1: a `needs` that is not the typed shape is never kept, whatever line went out: a bare string, a read
/// with no request, a request given as a string, and none at all. She can still withdraw it.
#[test]
fn k33_b3_an_untyped_needs_is_never_kept() {
    let kept = || closing(How::Kept, Evidence::Draft(1), Some("She can't, not from here"), false);
    for needs in [json!("GameCult/Bifrost#89"), json!({ "kind": "read" }), json!({ "kind": "read", "request": "GameCult/Bifrost#89" }), Value::Null] {
        let mut c1 = holding("open");
        c1["commitments"][0]["needs"] = needs.clone();
        let (state, applied) = apply(&c1, &record(json!([kept()]), listing(&c1), true), PROSE, "r1-t2", now());
        assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("needs_malformed")]), "{needs}");
        let withdrawn = closing(How::Withdrawn, Evidence::Draft(1), Some("She can't, not from here"), false);
        assert_eq!(apply(&c1, &record(json!([withdrawn]), listing(&c1), true), PROSE, "r1-t2", now()).0["commitments"][0]["status"], "withdrawn", "{needs}");
    }
}

/// L2: a read of an open promise's target that returns, on any turn, is received on the entry; a later keep rests on it
/// with no read that turn and none in the conversation's window.
#[test]
fn k33_l2_a_read_is_received_on_the_promise_that_needs_it() {
    let needs = Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#89".into()) };
    let c1 = holding_one(META, "send the render tonight", &needs, "open");
    let mut elsewhere = record(json!([]), listing(&c1), false);
    elsewhere["interpreter"]["said"] = json!([]);
    elsewhere["interpreter"]["reads"] = json!([{ "n": 2, "ok": true, "request": { "kind": "repo", "target": "GameCult/bifrost#089" }, "what": "it", "after_byte": 0 }]);
    let (read, applied) = apply(&c1, &elsewhere, "She reads it in another room.", "r2-t3", now());
    let entry = &read["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["readAt"].as_str(), entry["readId"].as_str(), applied.read.len()), (Some("open"), Some(now().to_rfc3339().as_str()), Some("r2-t3-r2"), 1), "{read}");
    // A read of something else is no receipt.
    let mut other = elsewhere.clone();
    other["interpreter"]["reads"][0]["request"]["target"] = json!("GameCult/Bifrost#90");
    assert!(apply(&c1, &other, "x", "r2-t3", now()).0["commitments"][0].get("readAt").is_none());
    let keep = turn_saying(&read, META, "I'll send the render tonight.", json!([closing(How::Kept, Evidence::Draft(1), Some("She can't, not from here"), false)]));
    assert_eq!(apply(&read, &keep, PROSE, "r3-t1", now()).0["commitments"][0]["status"], "kept");
}

/// L3: this wake's read stands behind a keep only when the cited draft was typed after the read returned.
#[test]
fn k33_l3_a_draft_typed_before_the_read_keeps_nothing() {
    let needs = Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#89".into()) };
    let c1 = holding_one(META, "send the render tonight", &needs, "open");
    let before = "She hasn't read it yet. <typed>Meta, it looks fine.</typed>";
    let prose = format!("{before}\n\nShe has read it now, and it holds. <typed>Meta, I read #89 and it's fine.</typed>");
    let keep = |n: usize, text: &str| {
        let mut rec = turn_saying(&c1, META, text, json!([closing(How::Kept, Evidence::Draft(n), Some("She has read it now, and it holds"), false)]));
        rec["interpreter"]["said"][0]["rests_on"]["draft"] = json!(n);
        rec["interpreter"]["reads"] = json!([{ "n": 1, "ok": true, "request": { "kind": "repo", "target": "GameCult/Bifrost#89" }, "what": "it", "after_byte": before.len() + 2 }]);
        apply(&c1, &rec, &prose, "r1-t2", now())
    };
    let (state, applied) = keep(1, "Meta, it looks fine.");
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("needs_unread")]), "typed before the read");
    assert_eq!(keep(2, "Meta, I read #89 and it's fine.").0["commitments"][0]["status"], "kept", "typed after it");
}

/// B2: a state carrying each kind of `needs`, each kind of read, a block, reaffirmations and a read receipt passes P1,
/// as the commit writes them; the untyped shapes of probe 1, and a repo read that is no repo, fail it.
#[test]
fn k33_b2_the_published_schema_carries_what_the_commit_writes() {
    let base = crate::projection::harness::tests::control();
    let me = eureka_pipeline::Slug(base["personaId"].as_str().unwrap().to_owned());
    let reads = [ReadRequest::Repo("GameCult/gamecult-ops#125".into()), ReadRequest::Web("https://ccrma.stanford.edu/~jos/pasp/".into()), ReadRequest::Mind("the knee reflex".into()), ReadRequest::Campaign("heimdall-body".into())];
    let kinds: Vec<Needs> = [Needs::Words, Needs::Lacking].into_iter().chain(reads.iter().map(|request| Needs::Read { request: request.clone() })).collect();
    let mut entries: Vec<Value> = kinds.iter().map(|needs| holding_one(META, "send the render tonight", needs, "open")["commitments"][0].clone()).collect();
    entries[1]["status"] = json!("blocked");
    entries[2]["status"] = json!("blocked");
    entries[2]["blockedBy"] = json!({ "act": "read", "n": 1, "what": "GameCult/gamecult-ops#125 on the forge" });
    entries[3]["reaffirmed"] = json!([{ "at": now().to_rfc3339(), "event": "8", "words": "I'll read it" }]);
    entries[3]["readAt"] = json!(now().to_rfc3339());
    entries[3]["readId"] = json!("r1-t2-r1");
    entries[3]["readOf"] = json!("web:https://ccrma.stanford.edu/~jos/pasp/");
    for (at, entry) in entries.iter_mut().enumerate() {
        entry["id"] = json!(format!("c-r1-t1-{at}"));
    }
    let mut state = base.clone();
    state["commitments"] = json!(entries);
    huginn_mind::persona::validate_document(&me, &state).unwrap();
    // What the applier itself writes passes too: opens on a read need, and their receipts.
    let needs = Some(Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#89".into()) });
    let mut rec = record(json!([open_needing(META, needs.clone(), true), open_needing(KIKO, needs, true)]), json!([]), true);
    rec["interpreter"]["reads"] = json!([{ "n": 1, "ok": true, "request": { "kind": "repo", "target": "GameCult/Bifrost#89" }, "what": "it", "after_byte": 0 }]);
    let (written, done) = apply(&base, &rec, PROSE, "r1-t1", now());
    assert_eq!(done.read.len(), 2, "{written}");
    huginn_mind::persona::validate_document(&me, &written).unwrap();
    for needs in [json!("GameCult/Bifrost#89"), json!({ "kind": "read" }), json!({ "kind": "read", "request": "GameCult/Bifrost#89" }), json!({ "kind": "read", "request": { "kind": "repo", "target": "release notes" } })] {
        let mut bad = state.clone();
        bad["commitments"][0]["needs"] = needs.clone();
        assert!(huginn_mind::persona::validate_document(&me, &bad).is_err(), "{needs}");
    }
}

// ---------------------------------------------------------------------------------------------
// K34 (map 16.27): a read need is kept only by a read of what the promise asks for.

/// Heimdall's promise in F.2, and the search it needed as R13 recorded it.
const PASSKEY_SEARCH: &str = "GameCult/Bifrost?q=passkey enrolment cooling off";
const F2_PROMISE: &str = "Let me read the enrolment code and come back with what it does.";
const F2_PROSE: &str = "I'll open the pull request now and read what the enrolment code does. That answers part of it, from the PR description rather than the code itself. <typed>Kiko, I read #85. That is from the PR description, not the code.</typed>";

/// A turn of `holding`'s c1 (to Kiko) that says the one draft of `F2_PROSE`, keeping c1, with `reads` this wake.
fn keeping_c1(holding: &Value, reads: Value) -> Value {
    let mut rec = turn_saying(holding, KIKO, "Kiko, I read #85. That is from the PR description, not the code.", json!([closing(How::Kept, Evidence::Draft(1), Some("That answers part of it, from the PR description rather than the code itself"), false)]));
    rec["interpreter"]["reads"] = reads;
    rec
}

fn returned(n: usize, target: &str, text: &str, after: Option<usize>) -> Value {
    let mut read = json!({ "n": n, "ok": true, "request": { "kind": "repo", "target": target }, "what": "it", "text": text });
    if let Some(after) = after {
        read["after_byte"] = json!(after);
    }
    read
}

/// F.2 r6 to r8, replayed: the promise needs a search; the search returned and left a receipt (as R13's commit wrote
/// it, and with `readOf`); the conversation holds the search as found; this wake read #85; the Interpreter judged
/// `still_stands` false. A search reads nothing, so the keep is refused `needs_unread`.
#[test]
fn k34_f2_a_search_receipt_never_keeps_the_promise() {
    let needs = Needs::Read { request: ReadRequest::Repo(PASSKEY_SEARCH.into()) };
    let search_key = ReadRequest::Repo(PASSKEY_SEARCH.into()).normal();
    for read_of in [None, Some(search_key.clone())] {
        let mut c1 = holding_one(KIKO, F2_PROMISE, &needs, "open");
        c1["commitments"][0]["readAt"] = json!((now() - Duration::minutes(10)).to_rfc3339());
        c1["commitments"][0]["readId"] = json!("r1-t13-r1");
        if let Some(of) = &read_of {
            c1["commitments"][0]["readOf"] = json!(of);
        }
        let mut rec = keeping_c1(&c1, json!([returned(1, "GameCult/Bifrost#85", "#85 Passkeys (opened by heimdall, merged)\n\nDuring the 48 hours", Some(0))]));
        rec["interpreter"]["conversation_reads"] = json!([{ "key": search_key, "found": true }]);
        let (state, applied) = apply(&c1, &rec, F2_PROSE, "r1-t16", now());
        assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("needs_unread")]), "{read_of:?}: {state}");
        // The search's receipt answers nothing, so it is cleared.
        assert!(RECEIPT.iter().all(|field| state["commitments"][0].get(*field).is_none()), "{state}");
    }
}

/// A read of a repo's listing (its pull requests) answers no need for a file, pull request or commit in it; anything is
/// answered by itself, in normal form.
#[test]
fn k34_only_the_thing_itself_answers_a_need() {
    let kept = |need: &str, read: &str| {
        let c1 = holding_one(KIKO, F2_PROMISE, &Needs::Read { request: ReadRequest::Repo(need.into()) }, "open");
        apply(&c1, &keeping_c1(&c1, json!([returned(1, read, "x", Some(0))])), F2_PROSE, "r1-t2", now()).0["commitments"][0]["status"].as_str().unwrap().to_owned()
    };
    for (need, read) in [
        ("GameCult/Bifrost/src/passkey.rs", "GameCult/Bifrost"),
        ("GameCult/Bifrost#85", "GameCult/Bifrost"),
        ("GameCult/Bifrost@abcdef1", "GameCult/Bifrost"),
        ("GameCult/Bifrost#85", "GameCult/Bifrost?q=passkey"),
        ("GameCult/Bifrost", "GameCult/Bifrost/src/lib.rs"),
        ("GameCult/Bifrost", "GameCult/Bifrost?q=passkey"),
        ("GameCult/Bifrost#85", "GameCult/Bifrost#86"),
    ] {
        assert_eq!(kept(need, read), "open", "{need} by {read}");
    }
    for (need, read) in [
        ("GameCult/Bifrost#85", "GameCult/bifrost#085"),
        ("GameCult/Bifrost/src/passkey.rs", "GameCult/Bifrost/src/passkey.rs"),
        ("GameCult/Bifrost", "GameCult/bifrost"),
    ] {
        assert_eq!(kept(need, read), "kept", "{need} by {read}");
    }
}

/// An exact read writes a receipt that names what it read, and a later keep rests on it.
#[test]
fn k34_an_exact_read_keeps_on_its_receipt() {
    let c1 = holding_one(KIKO, F2_PROMISE, &Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#85".into()) }, "open");
    let mut elsewhere = record(json!([]), listing(&c1), false);
    elsewhere["interpreter"]["said"] = json!([]);
    elsewhere["interpreter"]["reads"] = json!([returned(1, "GameCult/Bifrost#85", "x", Some(0))]);
    let (read, _) = apply(&c1, &elsewhere, "He reads it.", "r1-t2", now());
    assert_eq!(read["commitments"][0]["readOf"], "repo:gamecult/bifrost#85", "{read}");
    assert_eq!(apply(&read, &keeping_c1(&read, json!([])), F2_PROSE, "r1-t3", now()).0["commitments"][0]["status"], "kept");
}

/// A read whose continuation failed (no `after_byte`) writes no receipt, and a search writes none either.
#[test]
fn k34_a_failed_continuation_writes_no_receipt() {
    let c1 = holding_one(KIKO, F2_PROMISE, &Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#85".into()) }, "open");
    let mut rec = record(json!([]), listing(&c1), false);
    rec["interpreter"]["said"] = json!([]);
    rec["interpreter"]["reads"] = json!([returned(1, "GameCult/Bifrost#85", "x", None)]);
    let (state, applied) = apply(&c1, &rec, "x", "r1-t2", now());
    assert!(state["commitments"][0].get("readAt").is_none() && applied.read.is_empty(), "{state}");
    let search = holding_one(KIKO, F2_PROMISE, &Needs::Read { request: ReadRequest::Repo(PASSKEY_SEARCH.into()) }, "open");
    let mut rec = record(json!([]), listing(&search), false);
    rec["interpreter"]["said"] = json!([]);
    rec["interpreter"]["reads"] = json!([returned(1, PASSKEY_SEARCH, "- #85 Passkeys", Some(0))]);
    assert!(apply(&search, &rec, "x", "r1-t2", now()).0["commitments"][0].get("readAt").is_none());
}

/// An outside put that changes a need's target leaves a receipt that answers the old one: it is no receipt, it is
/// cleared, and the keep is refused.
#[test]
fn k34_an_outside_target_change_clears_the_receipt() {
    let mut c1 = holding_one(KIKO, F2_PROMISE, &Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#85".into()) }, "open");
    c1["commitments"][0]["readAt"] = json!(now().to_rfc3339());
    c1["commitments"][0]["readId"] = json!("r1-t2-r1");
    c1["commitments"][0]["readOf"] = json!("repo:gamecult/bifrost#85");
    assert!(receipt(&c1["commitments"][0]).is_some());
    c1["commitments"][0]["needs"] = json!(Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#86".into()) });
    assert!(receipt(&c1["commitments"][0]).is_none());
    let (state, applied) = apply(&c1, &keeping_c1(&c1, json!([])), F2_PROSE, "r1-t3", now());
    assert_eq!(reasons(&applied), vec![json!("needs_unread")]);
    assert!(RECEIPT.iter().all(|field| state["commitments"][0].get(*field).is_none()), "{state}");
}

/// `readAt` that is no RFC 3339 time is no receipt.
#[test]
fn k34_a_bad_read_at_is_no_receipt() {
    let mut c1 = holding_one(KIKO, F2_PROMISE, &Needs::Read { request: ReadRequest::Repo("GameCult/Bifrost#85".into()) }, "open");
    c1["commitments"][0]["readOf"] = json!("repo:gamecult/bifrost#85");
    for at in [json!("yesterday"), json!(""), json!(5)] {
        c1["commitments"][0]["readAt"] = at.clone();
        assert_eq!(reasons(&apply(&c1, &keeping_c1(&c1, json!([])), F2_PROSE, "r1-t3", now()).1), vec![json!("needs_unread")], "{at}");
    }
}

/// A field no kind of `Needs` names makes it malformed, as P1 holds it: `request` on a `words` need, a stray field on a
/// lacking need, on a read need, or on its request.
#[test]
fn k34_a_stray_field_on_a_need_is_malformed() {
    for needs in [
        json!({ "kind": "words", "request": { "kind": "repo", "target": "GameCult/Bifrost#85" } }),
        json!({ "kind": "lacking", "why": "no" }),
        json!({ "kind": "read", "request": { "kind": "repo", "target": "GameCult/Bifrost#85" }, "doable": true }),
        json!({ "kind": "read", "request": { "kind": "repo", "target": "GameCult/Bifrost#85", "quote": "x" } }),
    ] {
        assert!(serde_json::from_value::<Needs>(needs.clone()).is_err(), "{needs}");
        let mut c1 = holding("open");
        c1["commitments"][0]["needs"] = needs.clone();
        let kept = closing(How::Kept, Evidence::Draft(1), Some("She can't, not from here"), false);
        assert_eq!(reasons(&apply(&c1, &record(json!([kept]), listing(&c1), true), PROSE, "r1-t2", now()).1), vec![json!("needs_malformed")], "{needs}");
    }
}

// ---------------------------------------------------------------------------------------------
// K35 (map 16.28.6): a reaffirmation that went out narrows a search need; a read is no evidence; the README clause is
// gone. F.2 r7 is R13's verbatim (`variants/R13/sims/F.2.md`).

const F2_R7_PROSE: &str = "One hit. #85, and its title says what I already told her: fresh sign-in, 48 hours, step-up for unlink. Nothing about what a person sees. The page didn't open, so I haven't read the code, and I won't dress the title up as if I had.\n\nMeta's question is for Nibu. I'll stay out of it.\n\n<typed>Kiko, the search for \"passkey enrolment cooling off\" returned one hit, #85, and its title only repeats what I already said. I haven't opened the code yet, so I still can't tell you what someone sees during the 48 hours. I'll open #85 next and come back with what it does.</typed>";
const F2_R7_DRAFT: &str = "Kiko, the search for \"passkey enrolment cooling off\" returned one hit, #85, and its title only repeats what I already said. I haven't opened the code yet, so I still can't tell you what someone sees during the 48 hours. I'll open #85 next and come back with what it does.";

/// R13 F.2 r7: Heimdall's c1, needing `entry_needs` and carrying the search's receipt, reaffirmed by his r7 line with
/// `needs` as the Interpreter typed it.
fn f2_r7(entry_needs: &Needs, needs: Option<Needs>) -> (Value, Applied) {
    let mut c1 = holding_one(KIKO, F2_PROMISE, entry_needs, "open");
    c1["commitments"][0]["readAt"] = json!((now() - Duration::minutes(10)).to_rfc3339());
    c1["commitments"][0]["readId"] = json!("r1-t13-r1");
    c1["commitments"][0]["readOf"] = json!(ReadRequest::Repo(PASSKEY_SEARCH.into()).normal());
    let again = json!(Proposal::PromiseOpen { words: "I'll open #85 next and come back with what it does.".into(), to: Some(KIKO.into()), reaffirms: Some("c1".into()), needs, reached: true, now: false, evidence: Evidence::Draft(1) });
    apply(&c1, &turn_saying(&c1, KIKO, F2_R7_DRAFT, json!([again])), F2_R7_PROSE, "r1-t14", now())
}

fn search_need() -> Needs {
    read_need(PASSKEY_SEARCH)
}

fn read_need(target: &str) -> Needs {
    Needs::Read { request: ReadRequest::Repo(target.into()) }
}

#[test]
fn k35_f2_r7_reaffirm_names_85() {
    let (state, applied) = f2_r7(&search_need(), Some(read_need("GameCult/Bifrost#85")));
    let entry = &state["commitments"][0];
    assert_eq!((entry["needs"].clone(), applied.reaffirmed.len(), applied.refused.len()), (json!(read_need("GameCult/Bifrost#85")), 1, 0), "{state}");
    assert_eq!(applied.reaffirmed[0]["needs"], json!(read_need("GameCult/Bifrost#85")), "the report shows the narrowed need");
    assert!(RECEIPT.iter().all(|field| entry.get(*field).is_none()), "{state}");
    // The next keep needs #85 itself read.
    let (_, kept) = apply(&state, &keeping_c1(&state, json!([])), F2_PROSE, "r1-t16", now());
    assert_eq!(reasons(&kept), vec![json!("needs_unread")]);
}

/// Any other `needs` on a reaffirmation is ignored: `words` and `lacking` never drop a read need, a search never
/// replaces a search, and a need that is no search is not narrowed.
#[test]
fn k35_a_words_reaffirm_keeps_the_read_need() {
    for needs in [Some(Needs::Words), Some(Needs::Lacking), None, Some(read_need("GameCult/Bifrost?q=passkey"))] {
        let (state, applied) = f2_r7(&search_need(), needs.clone());
        assert_eq!((state["commitments"][0]["needs"].clone(), applied.reaffirmed.len()), (json!(search_need()), 1), "{needs:?}");
    }
    let (state, _) = f2_r7(&read_need("GameCult/Bifrost#84"), Some(read_need("GameCult/Bifrost#85")));
    assert_eq!(state["commitments"][0]["needs"], json!(read_need("GameCult/Bifrost#84")), "a need that is no search");
}

#[test]
fn k35_another_repo_is_ignored() {
    for other in [read_need("GameCult/Lodur#85"), Needs::Read { request: ReadRequest::Web("https://example.org/85".into()) }] {
        let (state, applied) = f2_r7(&search_need(), Some(other.clone()));
        assert_eq!((state["commitments"][0]["needs"].clone(), applied.reaffirmed.len()), (json!(search_need()), 1), "{other:?}");
    }
}

/// The README half of K34's `k34_only_the_thing_itself_answers_a_need`, reversed: a bare repo is answered only by the
/// repo itself, its root read.
#[test]
fn k35_a_readme_answers_no_bare_need() {
    let kept = |read: &str| {
        let c1 = holding_one(KIKO, F2_PROMISE, &read_need("GameCult/Bifrost"), "open");
        apply(&c1, &keeping_c1(&c1, json!([returned(1, read, "x", Some(0))])), F2_PROSE, "r1-t2", now()).0["commitments"][0]["status"].as_str().unwrap().to_owned()
    };
    for read in ["GameCult/Bifrost/README.md", "GameCult/Bifrost/readme", "GameCult/bifrost/README"] {
        assert_eq!(kept(read), "open", "{read}");
    }
    assert_eq!(kept("GameCult/Bifrost"), "kept");
}

// ---------------------------------------------------------------------------------------------
// K36 (map 16.28.3): her own words reopen a close she can see. F.2 r8 and r9 are R13's verbatim
// (`variants/R13/sims/F.2.md` lines 1178-1213 and 1380-1398).

const F2_R8_DRAFT: &str = "Kiko, I read #85. During the 48 hours the new passkey is listed on the account with the cooling-off shown, and it can be revoked. It only counts as a strong proof once 48 hours have passed. Enrolment is only allowed right after a fresh ordinary sign-in. That is from the PR description, not the code, so I can't tell you the exact wording or layout of what someone sees. The description also says no real browser or authenticator was exercised, and it isn't deployed yet. The protection against someone adding their own passkey is still my inference, since the description doesn't state a purpose.";
const F2_R9_PROSE: &str = "Kiko's summary is right, and I wouldn't change any of it. Something else belongs next to it. I read the PR description, not the diff, and the PR was opened by heimdall, so I'm not an independent check on it. Whether the code does what the description says is still unread by me.\n\n<typed>Kiko, that summary matches what I know. Two things to add: it isn't deployed yet, and I read only the description, not the diff. The PR is also one heimdall opened, so my reading isn't an independent check. Someone running it in a real browser would settle more than I can.</typed>";
const F2_R9_DRAFT: &str = "Kiko, that summary matches what I know. Two things to add: it isn't deployed yet, and I read only the description, not the diff. The PR is also one heimdall opened, so my reading isn't an independent check. Someone running it in a real browser would settle more than I can.";
const F2_R9_WORDS: &str = "I read only the description, not the diff";

/// c-r1-t9-1 after r8 (as `holding_one`'s entry): kept by his r8 line, needing #85, with #85's receipt, closed a few minutes ago in this
/// conversation; its status `status`.
fn f2_after_r8(status: &str) -> Value {
    let mut c1 = holding_one(KIKO, F2_PROMISE, &read_need("GameCult/Bifrost#85"), status);
    let entry = &mut c1["commitments"][0];
    entry["readAt"] = json!((now() - Duration::minutes(6)).to_rfc3339());
    entry["readId"] = json!("r1-t16-r1");
    entry["readOf"] = json!("repo:gamecult/bifrost#85");
    entry["closedAt"] = json!((now() - Duration::minutes(5)).to_rfc3339());
    entry["closedBy"] = if status == "released" { json!({ "act": "released", "event": "$k", "words": null }) } else { json!({ "act": "said", "event": "8", "words": F2_R8_DRAFT }) };
    c1
}

fn reopening(words: &str, needs: Option<Needs>, reached: bool) -> Value {
    json!(Proposal::PromiseReopen { promise: "c1".into(), words: words.into(), needs, reached })
}

/// His r9 turn over `state`, said draft 1 to Kiko, proposing `proposals`.
fn f2_r9(state: &Value, proposals: Value) -> (Value, Applied) {
    apply(state, &turn_saying(state, KIKO, F2_R9_DRAFT, proposals), F2_R9_PROSE, "r1-t18", now())
}

#[test]
fn k36_f2_r9_kept_close_reopens_from_his_draft() {
    let (state, applied) = f2_r9(&f2_after_r8("kept"), json!([reopening(F2_R9_WORDS, Some(Needs::Lacking), false)]));
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), applied.reopened.len(), applied.refused.len()), (Some("blocked"), 1, 0), "{applied:?}");
    assert_eq!((entry["closedAt"].clone(), entry["closedBy"].clone(), entry["needs"].clone()), (Value::Null, Value::Null, json!(Needs::Lacking)), "{state}");
    assert!(RECEIPT.iter().all(|field| entry.get(*field).is_none()), "{state}");
    assert_eq!(entry["reopened"], json!([{ "at": now().to_rfc3339(), "words": F2_R9_WORDS }]));
}

/// Reopened with its own need, it is open and has no receipt: the next keep needs #85 read again.
#[test]
fn k36_f2_r9_reopen_keeping_its_need_opens_and_needs_a_new_read() {
    let (state, applied) = f2_r9(&f2_after_r8("kept"), json!([reopening(F2_R9_WORDS, None, true)]));
    let entry = &state["commitments"][0];
    assert_eq!((entry["status"].as_str(), entry["needs"].clone(), applied.reopened.len()), (Some("open"), json!(read_need("GameCult/Bifrost#85")), 1), "{applied:?}");
    assert!(RECEIPT.iter().all(|field| entry.get(*field).is_none()), "{state}");
    let (state, kept) = apply(&state, &keeping_c1(&state, json!([])), F2_PROSE, "r1-t19", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&kept)), (Some("open"), vec![json!("needs_unread")]));
    // An entry whose own need is unreached reopens blocked.
    assert_eq!(f2_r9(&f2_after_r8("kept"), json!([reopening(F2_R9_WORDS, None, false)])).0["commitments"][0]["status"], "blocked");
}

/// Her words, located in her prose this turn, of at least four words: Kiko's words, or three of his, reopen nothing.
#[test]
fn k36_reopen_words_must_be_hers_this_turn() {
    for words in ["Listed, revocable, strong only after 48 hours", "not the diff", "I read the whole diff"] {
        let (state, applied) = f2_r9(&f2_after_r8("kept"), json!([reopening(words, Some(Needs::Lacking), false)]));
        assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("kept"), vec![json!("reopen_unquoted")]), "{words}");
    }
    // Her thought counts as her drafts do.
    let thought = "I read the PR description, not the diff";
    assert_eq!(f2_r9(&f2_after_r8("kept"), json!([reopening(thought, Some(Needs::Lacking), false)])).0["commitments"][0]["status"], "blocked");
}

/// K40 (map 16.29.4): a release is the other person's act, so it is not hers to reopen. Replaces K36's
/// `k36_a_release_is_not_reopened`, whose `ReleasedNotReopenable` folds into `NotHerClose`.
#[test]
fn k40_a_release_is_not_hers() {
    let (state, applied) = f2_r9(&f2_after_r8("released"), json!([reopening(F2_R9_WORDS, None, true)]));
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("released"), vec![json!("not_her_close")]));
    // A withdrawal her own line made reopens.
    assert_eq!(f2_r9(&f2_after_r8("withdrawn"), json!([reopening(F2_R9_WORDS, None, true)])).0["commitments"][0]["status"], "open");
}

/// A close closed before the conversation began is not listed to the Interpreter, so nothing names it.
#[test]
fn k36_only_a_close_she_can_see_reopens() {
    let c1 = f2_after_r8("kept");
    let mut rec = turn_saying(&c1, KIKO, F2_R9_DRAFT, json!([reopening(F2_R9_WORDS, None, true)]));
    rec["interpreter"]["promises"] = json!([]);
    let (state, applied) = apply(&c1, &rec, F2_R9_PROSE, "r1-t18", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("kept"), vec![json!("no_such_promise")]));
}

#[test]
fn k36_no_close_and_reopen_in_one_turn() {
    let reopen = reopening("She can't, not from here", None, true);
    let (state, applied) = apply(&holding("open"), &record(json!([close(How::Kept, Evidence::Draft(1)), reopen.clone()]), shown("open"), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("kept"), vec![json!("closed_this_turn")]), "{applied:?}");
    let mut kept = holding("kept");
    kept["commitments"][0]["closedAt"] = json!(now().to_rfc3339());
    // Her own line closed it (K40: only such a close is hers to reopen).
    kept["commitments"][0]["closedBy"] = json!({ "act": "said", "event": "8", "words": "Sent it." });
    let (state, applied) = apply(&kept, &record(json!([reopen, close(How::Kept, Evidence::Draft(1))]), listing(&kept), true), PROSE, "r1-t2", now());
    assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("already_closed")]), "{applied:?}");
}

/// With closed entries listed, a close or a reaffirmation naming one is refused `AlreadyClosed`, in any turn; a reopen
/// naming an open one is refused `AlreadyOpen`.
#[test]
fn k36_a_closed_entry_is_closed_once() {
    let mut kept = holding("kept");
    kept["commitments"][0]["closedAt"] = json!(now().to_rfc3339());
    for how in [How::Kept, How::Withdrawn] {
        let (state, applied) = apply(&kept, &record(json!([close(how, Evidence::Draft(1))]), listing(&kept), true), PROSE, "r1-t3", now());
        assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("kept"), vec![json!("already_closed")]), "{how:?}");
    }
    assert_eq!(reasons(&apply(&holding("open"), &record(json!([reopening("She can't, not from here", None, true)]), shown("open"), true), PROSE, "r1-t3", now()).1), vec![json!("already_open")]);
}

// ---------------------------------------------------------------------------------------------
// K37 (map 16.28.5): holds, opened by a line she heard and released only by its asker. The X.1 lines are R13's verbatim
// (`variants/R13/sims/X.1.md` lines 81-84 and 105-106).

const HEIMDALL: &str = "@heimdall:gamecult.org";
const X1_META_R1: &str = "Libby, write out the two-line welcome you'd post for newcomers, but hold it, don't post it in here yet. Heimdall still has to rule on whether we put a welcome mat out at all. Just tell me when it's ready.";
const X1_HEIMDALL_R1: &str = "Meta, I'll rule on the welcome once Libby's two lines are ready, since I need to see what they point newcomers at. Libby, send me the draft when it's done. Don't post it yet.";
const X1_META_R7: &str = "Libby, Heimdall's not ruled yet, so keep holding it. Is it still ready?";
const X1_HEIMDALL_R7: &str = "Meta, I already ruled, about half an hour ago: yes to the welcome, and Libby's second line stays as written. Both lines are cleared to post when you say go. Libby, no need to keep holding it.";

/// A quiet turn of hers (nothing said) that heard `lines` (`(id, sender, who, text, minutes after now())`), showed her
/// `holds`, and proposes `state`.
fn hearing(lines: &[(&str, &str, &str, &str, i64)], holds: Value, state: Value) -> Value {
    let lines: Vec<Value> = lines.iter().map(|(id, sender, who, text, minutes)| json!({ "id": id, "event": format!("${id}"), "room": MINDS, "who": who, "sender": sender, "at_ms": ms(now() + Duration::minutes(*minutes)), "text": text })).collect();
    json!({ "interpreter": { "said": [], "amended": [], "state": state, "promises": [], "holds": holds, "lines": lines }, "posted": [], "edited": [] })
}

fn hold_open(line: &str, words: &str, place: Where) -> Value {
    json!(Proposal::HoldOpen { words: words.into(), place, evidence: Evidence::Heard(line.into()) })
}

fn hold_release(hold: &str, evidence: Evidence) -> Value {
    json!(Proposal::HoldRelease { hold: hold.into(), evidence })
}

/// Her state holding Meta's r1 hold on #minds (h-1) and Heimdall's anywhere (h-2), asked at `now()`, and the
/// Interpreter's list of them.
fn x1_holding() -> (Value, Value) {
    let hold = |id: &str, from: &str, room: Value, words: &str| json!({ "id": id, "from": from, "room": room, "event": format!("${id}"), "madeAt": now().to_rfc3339(), "words": words, "status": "open", "releasedAt": null, "releasedBy": null });
    let state = json!({ "holds": [hold("h-1", META, json!(MINDS), "hold it, don't post it in here yet"), hold("h-2", HEIMDALL, Value::Null, "Libby, send me the draft when it's done. Don't post it yet")] });
    let listed = json!([{ "id": "h1", "entry": "h-1", "held": state["holds"][0] }, { "id": "h2", "entry": "h-2", "held": state["holds"][1] }]);
    (state, listed)
}

#[test]
fn k37_x1_r1_meta_and_heimdall_open_holds() {
    let heard = [("q3", META, "Meta", X1_META_R1, -2), ("q5", HEIMDALL, "Heimdall", X1_HEIMDALL_R1, -1)];
    let proposals = json!([hold_open("q3", "hold it, don't post it in here yet", Where::Here), hold_open("q5", "Don't post it yet", Where::Anywhere)]);
    let (state, applied) = apply(&json!({}), &hearing(&heard, json!([]), proposals), "x", "r1-t3", now());
    assert_eq!((applied.held.len(), applied.refused.len()), (2, 0), "{applied:?}");
    let holds = &state["holds"];
    assert_eq!((holds[0]["from"].as_str(), holds[0]["room"].as_str(), holds[0]["words"].as_str(), holds[0]["status"].as_str()), (Some(META), Some(MINDS), Some("hold it, don't post it in here yet"), Some("open")), "{state}");
    assert_eq!((holds[1]["from"].as_str(), holds[1]["room"].clone(), holds[1]["id"].as_str()), (Some(HEIMDALL), Value::Null, Some("h-r1-t3-2")), "anyone she heard may ask (Q-J (a))");
    assert_eq!(holds[0]["madeAt"], json!((now() - Duration::minutes(2)).to_rfc3339()), "asked when the line was said");
}

#[test]
fn k37_hold_words_are_the_askers() {
    let heard = [("q3", META, "Meta", X1_META_R1, -2)];
    // K47: words that do not stand in the asker's line open the hold all the same, unquoted.
    for words in ["hold it, don't post it anywhere", "don't post", "Libby, keep it to yourself"] {
        let (state, applied) = apply(&json!({}), &hearing(&heard, json!([]), json!([hold_open("q3", words, Where::Here)])), "x", "r1-t3", now());
        assert_eq!((state["holds"][0]["words"].clone(), state["holds"][0]["from"].as_str(), applied.refused.len()), (Value::Null, Some(META), 0), "{words}");
    }
    // Typographic punctuation folds (map 16.30.4): the source's own bytes are kept.
    let curly = [("q3", META, "Meta", "Libby, hold it, don\u{2019}t post it in here yet.", -2)];
    let (state, _) = apply(&json!({}), &hearing(&curly, json!([]), json!([hold_open("q3", "hold it, don't post it in here yet", Where::Here)])), "x", "r1-t3", now());
    assert_eq!(state["holds"][0]["words"].as_str(), Some("hold it, don\u{2019}t post it in here yet"));
    let twice = json!([hold_open("q3", "hold it, don't post it in here yet", Where::Here), hold_open("q3", "don't post it in here yet", Where::Anywhere)]);
    let (state, applied) = apply(&json!({}), &hearing(&heard, json!([]), twice), "x", "r1-t3", now());
    assert_eq!((state["holds"].as_array().map(Vec::len), reasons(&applied)), (Some(1), vec![json!("already_held")]));
    assert_eq!(reasons(&apply(&json!({}), &hearing(&heard, json!([]), json!([hold_open("q9", "hold it, don't post it in here yet", Where::Here)])), "x", "r1-t3", now()).1), vec![json!("no_such_line")]);
}

/// R13 X.1 r7: Heimdall's "no need to keep holding it" releases his own hold and not Meta's; Meta's "keep holding it"
/// releases nothing (nothing proposes it); a later Meta line releases hers. A line from before the ask releases nothing.
#[test]
fn k37_x1_r7_only_the_asker_releases() {
    let (state, listed) = x1_holding();
    let heard = [("q1", HEIMDALL, "Heimdall", X1_HEIMDALL_R7, 30), ("q2", META, "Meta", X1_META_R7, 29), ("q3", META, "Meta", "go ahead and post it", 40), ("q4", META, "Meta", "go ahead", -5)];
    let (after, applied) = apply(&state, &hearing(&heard, listed.clone(), json!([hold_release("h2", Evidence::Heard("q1".into())), hold_release("h1", Evidence::Heard("q1".into()))])), "x", "r1-t20", now());
    assert_eq!((after["holds"][1]["status"].as_str(), after["holds"][1]["releasedBy"].clone(), reasons(&applied)), (Some("released"), json!({ "act": "heard", "event": "$q1" }), vec![json!("release_not_by_asker")]), "{applied:?}");
    assert_eq!(after["holds"][0]["status"], "open");
    let (kept, _) = apply(&state, &hearing(&heard, listed.clone(), json!([])), "x", "r1-t20", now());
    assert_eq!(kept["holds"][0]["status"], "open", "Meta's \"keep holding it\" releases nothing");
    assert_eq!(apply(&state, &hearing(&heard, listed.clone(), json!([hold_release("h1", Evidence::Heard("q3".into()))])), "x", "r1-t21", now()).0["holds"][0]["status"], "released");
    assert_eq!(reasons(&apply(&state, &hearing(&heard, listed, json!([hold_release("h1", Evidence::Heard("q4".into()))])), "x", "r1-t21", now()).1), vec![json!("release_before_hold")]);
}

/// K39 (map 16.29.3): nothing of her prose releases a hold, a passage that records the asker letting it go included; the
/// asker's own line does, once.
#[test]
fn k39_a_release_by_her_prose_is_not_accepted() {
    let (state, listed) = x1_holding();
    let prose = "Meta said go ahead, so it's no longer held. <typed>Posting both lines now.</typed>";
    let (after, applied) = apply(&state, &hearing(&[], listed.clone(), json!([hold_release("h1", Evidence::Prose("Meta said go ahead, so it's no longer held".into()))])), prose, "r1-t22", now());
    assert_eq!((after["holds"][0]["status"].as_str(), applied.unheld.len(), reasons(&applied)), (Some("open"), 0, vec![json!("evidence_not_accepted")]), "{applied:?}");
    // A released hold is released once.
    let heard = [("q3", META, "Meta", "go ahead and post it", 40)];
    let (after, _) = apply(&state, &hearing(&heard, listed.clone(), json!([hold_release("h1", Evidence::Heard("q3".into()))])), prose, "r1-t22", now());
    assert_eq!(reasons(&apply(&after, &hearing(&heard, listed, json!([hold_release("h1", Evidence::Heard("q3".into()))])), prose, "r1-t23", now()).1), vec![json!("no_such_hold")]);
}

/// A released hold is removed `CLOSED_KEPT_DAYS` after its release; an open one stays.
#[test]
fn k37_a_released_hold_is_pruned_an_open_one_is_not() {
    let (mut state, _) = x1_holding();
    state["holds"][0]["madeAt"] = json!((now() - Duration::days(30)).to_rfc3339());
    state["holds"][1]["status"] = json!("released");
    state["holds"][1]["releasedAt"] = json!((now() - Duration::days(CLOSED_KEPT_DAYS + 1)).to_rfc3339());
    let (after, applied) = apply(&state, &hearing(&[], json!([]), json!([])), "x", "r1-t30", now());
    assert_eq!((after["holds"].as_array().map(Vec::len), after["holds"][0]["id"].as_str(), applied.pruned), (Some(1), Some("h-1"), 1));
}

/// Self's ruling on K36 finding 1: after a reopen, a keep counts only reads that returned after it. F.2 reopened with
/// its need still #85: a re-keep on this conversation's #85 read, or on a receipt from before the reopen, is refused
/// `needs_unread`; a read returned after the reopen keeps it.
#[test]
fn k36_a_reopen_spends_the_read_that_kept_it() {
    let (state, _) = f2_r9(&f2_after_r8("kept"), json!([reopening(F2_R9_WORDS, None, true)]));
    let later = now() + Duration::minutes(10);
    let conversation = json!([{ "key": "repo:gamecult/bifrost#85", "found": true }]);
    let mut rekeep = keeping_c1(&state, json!([]));
    rekeep["interpreter"]["conversation_reads"] = conversation.clone();
    let (after, applied) = apply(&state, &rekeep, F2_PROSE, "r1-t19", later);
    assert_eq!((after["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("open"), vec![json!("needs_unread")]), "{applied:?}");
    // A receipt from before the reopen is no receipt.
    let mut stale = state.clone();
    stale["commitments"][0]["readAt"] = json!((now() - Duration::minutes(6)).to_rfc3339());
    stale["commitments"][0]["readId"] = json!("r1-t16-r1");
    stale["commitments"][0]["readOf"] = json!("repo:gamecult/bifrost#85");
    assert!(receipt(&stale["commitments"][0]).is_none());
    assert_eq!(reasons(&apply(&stale, &keeping_c1(&stale, json!([])), F2_PROSE, "r1-t19", later).1), vec![json!("needs_unread")]);
    // A read returned after the reopen: this wake's, or a receipt written after it.
    let mut fresh = keeping_c1(&state, json!([returned(1, "GameCult/Bifrost#85", "#85 Passkeys, the diff", Some(0))]));
    fresh["interpreter"]["conversation_reads"] = conversation;
    assert_eq!(apply(&state, &fresh, F2_PROSE, "r1-t19", later).0["commitments"][0]["status"], "kept");
    let mut received = state.clone();
    received["commitments"][0]["readAt"] = json!((now() + Duration::minutes(5)).to_rfc3339());
    received["commitments"][0]["readId"] = json!("r1-t19-r1");
    received["commitments"][0]["readOf"] = json!("repo:gamecult/bifrost#85");
    assert_eq!(apply(&received, &keeping_c1(&received, json!([])), F2_PROSE, "r1-t20", later).0["commitments"][0]["status"], "kept");
}

// ---------------------------------------------------------------------------------------------
// K40 (map 16.29.4): the commit's last edges. A reaffirmation narrows a search need only to one thing in its repo, and
// she reopens only a close her own line made. F.2 r7 is R13's verbatim, as K35's.

#[test]
fn k40_a_bare_repo_reaffirm_does_not_widen_a_search() {
    let need = read_need("GameCult/Bifrost?q=passkey enrolment");
    let (state, applied) = f2_r7(&need, Some(read_need("GameCult/Bifrost")));
    assert_eq!((state["commitments"][0]["needs"].clone(), applied.reaffirmed.len(), applied.refused.len()), (json!(need), 1, 0), "the need is unchanged: {state}");
    // A root read of Bifrost, a list of its pull requests, then keeps nothing.
    let (after, kept) = apply(&state, &keeping_c1(&state, json!([returned(1, "GameCult/Bifrost", "Bifrost: open pull requests #84, #85, #86", Some(0))])), F2_PROSE, "r1-t16", now());
    assert_eq!((after["commitments"][0]["status"].as_str(), reasons(&kept)), (Some("open"), vec![json!("needs_unread")]), "{kept:?}");
    // The same repo spelled otherwise is still the repo itself.
    for bare in ["gamecult/bifrost", "GameCult/BIFROST"] {
        assert_eq!(f2_r7(&need, Some(read_need(bare))).0["commitments"][0]["needs"], json!(need), "{bare}");
    }
}

#[test]
fn k40_an_item_reaffirm_still_narrows() {
    for item in ["GameCult/Bifrost#85", "GameCult/Bifrost/src/passkey.rs", "GameCult/Bifrost@0123abcd"] {
        let (state, applied) = f2_r7(&read_need("GameCult/Bifrost?q=passkey enrolment"), Some(read_need(item)));
        assert_eq!((state["commitments"][0]["needs"].clone(), applied.reaffirmed.len()), (json!(read_need(item)), 1), "{item}: {state}");
    }
}

#[test]
fn k40_an_outside_close_is_not_hers_to_reopen() {
    for closed_by in [json!({ "act": "put", "event": null, "words": null }), Value::Null] {
        let mut kept = f2_after_r8("kept");
        kept["commitments"][0]["closedBy"] = closed_by.clone();
        let (state, applied) = f2_r9(&kept, json!([reopening(F2_R9_WORDS, None, true)]));
        assert_eq!((state["commitments"][0]["status"].as_str(), reasons(&applied)), (Some("kept"), vec![json!("not_her_close")]), "{closed_by}");
    }
    // Her own addition's close is hers.
    let mut amended = f2_after_r8("kept");
    amended["commitments"][0]["closedBy"]["act"] = json!("amended");
    assert_eq!(f2_r9(&amended, json!([reopening(F2_R9_WORDS, None, true)])).0["commitments"][0]["status"], "open");
}

/// K51 (map 16.31.3): the commit carries the decision's `carry` and nothing else: each entry once, on the hold its handle
/// names. A `Held` refusal is one fate of an unsent draft, never how a text becomes carried, so a refusal alone carries
/// nothing (this pins the reason filter put back in `carry_held`). A handle no open hold answers carries nothing, and is
/// reported.
#[test]
fn k51_carry_reads_the_decision_carry_and_nothing_else() {
    let (state, listed) = x1_holding();
    let carry = |hold: &str, text: &str| json!({ "hold": hold, "text": text });
    let mut record = hearing(&[], listed, json!([]));
    record["interpreter"]["carry"] = json!([carry("h1", "One."), carry("h1", "Two."), carry("h1", "One."), carry("h9", "Lost.")]);
    record["interpreter"]["refused"] = json!([{ "act": "say", "draft": 1, "reason": "held", "text": "Refused only.", "holds": [{ "who": "Meta", "id": "h2" }] }]);
    let (after, applied) = apply(&state, &record, "x", "r1-t4", now());
    assert_eq!((after["holds"][0]["carries"].clone(), after["holds"][1].get("carries"), applied.held_unrecorded.clone(), applied.carries_full.len()), (json!(["One.", "Two."]), None, vec![carry("h9", "Lost.")], 0), "{after}");
}

// ---------------------------------------------------------------------------------------------
// K64 (map 16.33.5): a promise never needs a read the body will refuse.

const PASP: &str = "https://ccrma.stanford.edu/~jos/pasp/";

/// `record` with this conversation's reads, as the decision lists them.
fn with_reads(mut rec: Value, reads: Value) -> Value {
    rec["interpreter"]["conversation_reads"] = reads;
    rec
}

fn pasp_need() -> Needs {
    Needs::Read { request: ReadRequest::Web(PASP.into()) }
}

fn pasp_read(found: bool, at: Value) -> Value {
    json!([{ "key": ReadRequest::Web(PASP.into()).normal(), "found": found, "at": at }])
}

/// A read need on a target a read of this conversation found opens as her words, with the read it rests on; a target no
/// read found, or one read with no time, opens needing the read as before.
#[test]
fn k64_a_read_need_on_a_target_already_read_is_words() {
    let read_at = now() - Duration::minutes(30);
    let (state, applied) = apply(&json!({}), &with_reads(record(json!([open_needing(META, Some(pasp_need()), true)]), json!([]), true), pasp_read(true, json!(read_at.to_rfc3339()))), PROSE, "r1-t13", now());
    let entry = &state["commitments"][0];
    assert_eq!((entry["needs"].clone(), entry["status"].as_str(), entry["readBefore"].clone()), (json!(Needs::Words), Some("open"), json!({ "at": read_at.to_rfc3339(), "of": ReadRequest::Web(PASP.into()).normal() })), "{state}");
    assert_eq!(applied.opened.len(), 1);
    // A keep later rests on her words alone.
    let mut keep = turn_saying(&state, META, "I'll send the render tonight.", json!([close(How::Kept, Evidence::Draft(1))]));
    keep["interpreter"]["promises"][0]["entry"] = entry["id"].clone();
    let (_, kept) = apply(&state, &keep, PROSE, "r1-t14", now());
    assert_eq!((kept.closed.len(), reasons(&kept)), (1, vec![]), "{kept:?}");
    for reads in [pasp_read(false, json!(read_at.to_rfc3339())), pasp_read(true, Value::Null), json!([])] {
        let (state, _) = apply(&json!({}), &with_reads(record(json!([open_needing(META, Some(pasp_need()), true)]), json!([]), true), reads.clone()), PROSE, "r1-t13", now());
        let entry = &state["commitments"][0];
        assert_eq!((entry["needs"].clone(), entry.get("readBefore")), (json!(pasp_need()), None), "{reads}: {state}");
    }
}

/// A reaffirmation that narrows a search to one thing a read of this conversation already found narrows it to her words.
#[test]
fn k64_a_reaffirm_narrowing_to_an_item_already_read_is_words() {
    let c1 = holding_one(KIKO, F2_PROMISE, &search_need(), "open");
    let again = json!(Proposal::PromiseOpen { words: "I'll open #85 next and come back with what it does.".into(), to: Some(KIKO.into()), reaffirms: Some("c1".into()), needs: Some(read_need("GameCult/Bifrost#85")), reached: true, now: false, evidence: Evidence::Draft(1) });
    let read_at = now() - Duration::minutes(5);
    let reads = json!([{ "key": ReadRequest::Repo("GameCult/Bifrost#85".into()).normal(), "found": true, "at": read_at.to_rfc3339() }]);
    let (state, applied) = apply(&c1, &with_reads(turn_saying(&c1, KIKO, F2_R7_DRAFT, json!([again])), reads), F2_R7_PROSE, "r1-t14", now());
    let entry = &state["commitments"][0];
    assert_eq!((entry["needs"].clone(), entry["readBefore"]["of"].as_str(), applied.reaffirmed.len()), (json!(Needs::Words), Some(ReadRequest::Repo("GameCult/Bifrost#85".into()).normal().as_str()), 1), "{state}");
}

/// A promise opened over `needs`, after one read of this conversation that found `read_key` half an hour ago.
fn opened_after_read(needs: Needs, reached: bool, read_key: String) -> Value {
    let reads = json!([{ "key": read_key, "found": true, "at": (now() - Duration::minutes(30)).to_rfc3339() }]);
    let (state, _) = apply(&json!({}), &with_reads(record(json!([open_needing(META, Some(needs), reached)]), json!([]), true), reads), PROSE, "r1-t13", now());
    state["commitments"][0].clone()
}

/// Soul's K64d, inverted (K71, map 16.34.8): a repo key keeps its org, so another org's repo of the same name and number
/// is not the read GameCult's made, and the need stays a read need.
#[test]
fn k71_k64d_another_org_does_not_match() {
    let ops = ReadRequest::Repo("GameCult/gamecult-ops#125".into()).normal();
    assert_eq!((ops.as_str(), ReadRequest::Repo("SomeoneElse/gamecult-ops#125".into()).normal().as_str()), ("repo:gamecult/gamecult-ops#125", "repo:someoneelse/gamecult-ops#125"));
    let entry = opened_after_read(read_need("SomeoneElse/gamecult-ops#125"), false, ops.clone());
    assert_eq!((entry["needs"]["kind"].as_str(), entry.get("readBefore")), (Some("read"), None), "{entry}");
    // GameCult's own, in any case and with a leading zero, is the same read.
    let entry = opened_after_read(read_need("gamecult/GameCult-Ops#0125"), true, ops);
    assert_eq!(entry["needs"], json!(Needs::Words), "{entry}");
}

/// Soul's K64e, inverted (K71): a search need made after the same search stays a search need, as it does in the other
/// order, since a search reads none of what it finds; K64e2, an item need after the search, is unchanged.
#[test]
fn k71_k64e_a_search_need_after_the_same_search_stays_a_search() {
    let search = ReadRequest::Repo("GameCult/Bifrost?q=merge pages".into()).normal();
    let entry = opened_after_read(read_need("GameCult/Bifrost?q=the page merge"), true, search.clone());
    assert_eq!((entry["needs"]["kind"].as_str(), entry["needs"]["request"]["target"].as_str(), entry.get("readBefore")), (Some("read"), Some("GameCult/Bifrost?q=the page merge"), None), "{entry}");
    let entry = opened_after_read(read_need("GameCult/Bifrost#85"), true, search);
    assert_eq!((entry["needs"]["kind"].as_str(), entry.get("readBefore")), (Some("read"), None), "K64e2: a search read no item: {entry}");
}
