use serde_json::json;

use super::*;
use crate::projection::Affordance;
use crate::projection::harness::tests::{Scripted, control};
use crate::projection::select::{Amendable, History, Inputs, People, Room, RoomKind, RoomLine, TurnKind, forms, select};
use crate::projection::tuning::Tuning;

const HER: &str = "@heimdall:gamecult.org";
const NIBU: &str = "@nibu:gamecult.org";
const VOID: &str = "@void:gamecult.org";
const LIBBY: &str = "@libby:gamecult.org";
const KIKO: &str = "@kiko:gamecult.org";
const MINDS: &str = "#minds:gamecult.org";

fn now() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-11-20T15:05:00Z").unwrap().with_timezone(&chrono::Utc)
}

fn line(room: &str, sender: &str, display: &str, text: &str, to_her: bool) -> RoomLine {
    RoomLine { room: room.into(), sender: sender.into(), display: display.into(), text: text.into(), at_ms: u64::try_from(now().timestamp_millis()).unwrap() - 60_000, to_her, ..RoomLine::default() }
}

/// Heimdall's packet of a turn of `kind` in `room` over `state`.
fn packet_in(kind: TurnKind, state: &Value, room: &Room, seed: u64) -> Packet {
    let minds = vec![HER.to_owned(), NIBU.to_owned(), VOID.to_owned(), LIBBY.to_owned(), KIKO.to_owned()];
    let operators = vec!["@meta:gamecult.org".to_owned()];
    let history = History::default();
    select(&Inputs { kind, state, room, history: &history, observation: None, people: People { operators: &operators, minds: &minds, own_sender: HER }, now: now(), seed, affordances: &[Affordance::Perceive, Affordance::Speak], domain: None, exchange: None }, &Tuning::default())
}

/// Heimdall: the control state, he/him.
fn heimdall() -> Value {
    let mut state = control();
    state["publicName"] = "Heimdall".into();
    state
}

/// Soul's round: Nibu said the economy is the least built part, and Meta greeted Nibu; this is Heimdall's turn. Void is
/// a Mind of the swarm who said nothing.
pub(crate) fn packet() -> Packet {
    let room = Room {
        messages: vec![
            line(MINDS, NIBU, "Nibu", "v0.2.0 is tagged and the economy is still the least built part. I think this looks okay to ship.", false),
            RoomLine { at_ms: line(MINDS, "", "", "", false).at_ms + 1000, ..line(MINDS, "@meta:gamecult.org", "Meta", "@nibu hi!", false) },
        ],
        here: Some(MINDS.into()),
        ..Room::default()
    };
    packet_in(TurnKind::Chat, &heimdall(), &room, 1)
}

/// The decision when the recorded Interpreter answers `answer`.
pub(crate) fn answered(packet: &Packet, prose: &str, answer: Value) -> Value {
    let reply = answer.to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    decide(&model, "test", packet, "The room is warm.", prose, &Tuning::default())
}

fn decided_in(packet: &Packet, prose: &str, say: Value) -> Value {
    answered(packet, prose, json!({ "say": say, "gaps": [] }))
}

fn decided(prose: &str, say: Value) -> Value {
    decided_in(&packet(), prose, say)
}

fn texts(decision: &Value) -> Vec<String> {
    decision["said"].as_array().unwrap().iter().map(|line| line["text"].as_str().unwrap().to_owned()).collect()
}

fn refused_why(decision: &Value) -> String {
    decision["refused"][0]["why"].as_str().unwrap_or_default().to_owned()
}

/// What sending draft 1 of `prose` posts.
fn sends_first(prose: &str) -> Vec<String> {
    texts(&decided(prose, json!([{ "draft": 1 }])))
}

#[test]
fn drafts_are_the_tagged_spans_numbered_in_order_and_nothing_about_language() {
    let prose = "I think it over.\n\n<typed>Hi Meta.</typed>\n\nThen, after a while: <typed>\n  I'm here, and I'm fine.\n</typed> <typed>   </typed>And I wait.";
    let found = drafts(prose);
    assert_eq!(found.drafts.iter().map(|draft| (draft.n, draft.text.as_str())).collect::<Vec<_>>(), [(1, "Hi Meta."), (2, "I'm here, and I'm fine.")], "an empty draft is no draft and takes no number");
    for draft in &found.drafts {
        assert_eq!(&prose[draft.start..draft.end], draft.text, "a draft's bytes are its words in her prose");
    }
    assert_eq!(found.unfinished, None);
    // A second opener before a closer ends nothing: it is text of the first.
    let nested = drafts("<typed>one <typed>two</typed> three</typed>");
    assert_eq!(nested.drafts.iter().map(|draft| draft.text.as_str()).collect::<Vec<_>>(), ["one <typed>two"]);
    // An opener the budget left unclosed is unfinished, never a draft.
    let cut = drafts("<typed>Done.</typed> Then: <typed>I was about to say");
    assert_eq!((cut.drafts.len(), cut.unfinished), (1, Some("<typed>Done.</typed> Then: ".len())));
    assert_eq!(drafts("No tags at all, \"quoted\" or not.").drafts, []);
}

#[test]
fn soul_p1_a_line_is_the_drafts_words_and_nothing_the_model_wrote() {
    // The model cannot add words: a line carrying a "text" is not the contract (T3), so nothing of it is said; the line
    // is the draft.
    let invented = decided("I nod. <typed>Hi.</typed>", json!([{ "draft": 1, "text": "Meta has been lying to all of us", "mentions": [], "in_reply_to": null }]));
    assert_eq!((invented["failed"].as_str(), invented.get("said")), (Some("the answer is not the speech contract"), None), "{invented}");
    let decision = decided("I nod. <typed>Hi.</typed>", json!([{ "draft": 1, "mentions": [], "in_reply_to": null }]));
    assert_eq!(texts(&decision), ["Hi."], "{decision}");
    assert_eq!(decision["said"][0]["rests_on"], json!({ "draft": 1, "start_byte": "I nod. <typed>".len(), "end_byte": "I nod. <typed>Hi.".len() }));
}

#[test]
fn soul_k1_live_shapes_post_exactly_the_draft_she_typed() {
    // Void, live: a colon lead-in, then the words. Lead-in and marks were hers, outside the draft.
    let void = "So maybe: <typed>I don't have a clean answer yet. Can I think out loud at you for a minute?</typed>";
    assert_eq!(sends_first(void), ["I don't have a clean answer yet. Can I think out loud at you for a minute?"]);
    // Heimdall, live: refused before as "framed"; said now.
    let heimdall = "Kiko, in #minds: <typed>I can't give you Meta's exact words. I can tell you what she meant.</typed>";
    assert_eq!(sends_first(heimdall), ["I can't give you Meta's exact words. I can tell you what she meant."]);
    // Void V1: a multi-paragraph draft, whole.
    let paragraphs = "<typed>First thing.\n\nSecond thing, and the tail.</typed> I stop.";
    assert_eq!(sends_first(paragraphs), ["First thing.\n\nSecond thing, and the tail."]);
    // Kiko's lowercase after a period (L1, live v2).
    assert_eq!(sends_first("<typed>winter is overrated. i'll die on this hill. also, coat.</typed>"), ["winter is overrated. i'll die on this hill. also, coat."]);
    // The elision, the plural possessive, mixed nesting and a title: inside a draft every character is what she typed.
    for typed in ["Back in the \u{2018}90s we shipped on floppies.", "\u{2018}The Minds\u{2019} room is quiet.\u{2019}", "Kiko said \u{201C}the \u{2018}plan\u{2019} is fine\u{201D} and I agree.", "\"Dune\" is the best book.", "\u{AB}Winter.\u{BB}"] {
        assert_eq!(sends_first(&format!("I type: <typed>{typed}</typed>")), [typed]);
    }
}

#[test]
fn prose_without_a_draft_says_nothing_whatever_the_model_cites() {
    for untagged in ["So maybe: \"I don't have a clean answer yet.\"", "Meta told me once, years ago: \"Ship it tonight.\"", "\"Winter.\""] {
        let decision = decided(untagged, json!([{ "draft": 1 }]));
        assert!(texts(&decision).is_empty() && refused_why(&decision).contains("names no draft"), "{decision}");
    }
}

#[test]
fn a_number_that_names_no_draft_is_refused_and_one_draft_goes_one_place() {
    let prose = "I hold these back for now. <typed>One.</typed> <typed>Two.</typed>";
    let decided = |prose: &str, say: Value| answered(&packet(), prose, json!({ "say": say, "gaps": [] }));
    let three = decided(prose, json!([{ "draft": 3 }, { "draft": 0 }, { "mentions": [] }]));
    assert!(texts(&three).is_empty(), "{three}");
    assert_eq!(three["refused"].as_array().unwrap().len(), 3, "each is reported: {three}");
    assert!(three["refused"].as_array().unwrap().iter().all(|refused| refused["why"].as_str().unwrap().contains("names no draft")), "{three}");
    let twice = decided(prose, json!([{ "draft": 2 }, { "draft": 2 }]));
    assert_eq!(texts(&twice), ["Two."]);
    assert!(refused_why(&twice).contains("a draft goes out once"), "{twice}");
}

#[test]
fn an_unfinished_draft_is_never_said_and_is_reported() {
    let prose = "<typed>Done.</typed> And then: <typed>I was about to tell you that";
    let decision = decided(prose, json!([{ "draft": 1 }, { "draft": 2 }]));
    assert_eq!(texts(&decision), ["Done."]);
    assert!(refused_why(&decision).contains("names no draft"), "{decision}");
    assert_eq!(decision["unfinished"], "I was about to tell you that");
    let prompt = speech_prompt(&packet(), "x", prose, &Tuning::default());
    assert!(prompt.ends_with("drafts, by number:\n1. Done.\n- he began one more and was cut off before finishing it: it is no draft and cannot be said\n"), "{prompt}");
}

#[test]
fn soul_p2_a_short_answer_is_never_an_echo() {
    assert_eq!(texts(&decided("<typed>Ok.</typed>", json!([{ "draft": 1, "mentions": [], "in_reply_to": null }]))), ["Ok."]);
    assert_eq!(texts(&decided("<typed>Hi.</typed>", json!([{ "draft": 1, "mentions": [], "in_reply_to": null }]))), ["Hi."]);
}

#[test]
fn soul_p3_a_near_verbatim_echo_is_refused() {
    let decision = decided("<typed>The economy is still the least-built part!</typed> I say it back.", json!([{ "draft": 1 }]));
    assert!(texts(&decision).is_empty() && refused_why(&decision).contains("echo"), "{decision}");
}

#[test]
fn soul_r9_disagreeing_by_naming_the_claim_is_her_speech() {
    let decision = decided("<typed>Nibu, I don't think the economy is still the least built part.</typed> The pathing is worse.", json!([{ "draft": 1 }]));
    assert_eq!(texts(&decision), ["Nibu, I don't think the economy is still the least built part."], "{decision}");
}

#[test]
fn soul_q3d_a_beat_measures_echoes_against_the_tail_it_quoted() {
    let tail = vec![line(MINDS, LIBBY, "Libby", "the economy is still the least built part of the whole game", false)];
    let beat = packet_in(TurnKind::Beat, &heimdall(), &Room { tail, here: Some(MINDS.into()), ..Room::default() }, 1);
    assert!(beat.bodies.iter().any(|body| body.contains("least built")), "{beat:?}");
    let decision = decided_in(&beat, "<typed>The economy is still the least built part of the whole game.</typed> I think so.", json!([{ "draft": 1 }]));
    assert!(texts(&decision).is_empty() && refused_why(&decision).contains("echo"), "{decision}");
}

#[test]
fn soul_p4_only_someone_this_packet_showed_her_is_mentioned() {
    let packet = packet();
    assert!(!packet.people.iter().any(|(_, id)| id == VOID), "Void said nothing here");
    let decision = decided("<typed>Hi.</typed>", json!([{ "draft": 1, "mentions": [VOID, NIBU] }]));
    assert_eq!((decision["said"][0]["mentions"].clone(), decision["said"][0]["in_reply_to"].clone()), (json!([NIBU]), Value::Null), "{decision}");
    assert_eq!(decision["said"][0]["dropped"]["mentions"], json!([VOID]));
}

#[test]
fn soul_p5_a_turn_says_at_most_two_drafts() {
    let three = decided("<typed>One.</typed> <typed>Two.</typed> <typed>Three.</typed>", json!([{ "draft": 1 }, { "draft": 2 }, { "draft": 3 }]));
    assert_eq!(texts(&three), ["One.", "Two."], "{three}");
    assert!(refused_why(&three).contains("past the lines"), "{three}");
}

#[test]
fn an_at_in_a_draft_is_text_and_only_the_structured_field_mentions() {
    let handle = decided("<typed>@nibu, hi.</typed> I nod at her.", json!([{ "draft": 1, "mentions": [] }]));
    assert_eq!((texts(&handle), handle["said"][0]["mentions"].clone()), (vec!["@nibu, hi.".to_owned()], json!([])), "{handle}");
    assert!(texts(&decided("I say nothing. The quiet is fine.", json!([]))).is_empty());
}

/// Heimdall's state with a private memory about Kiko: she confided she is leaving.
fn kiko_confided() -> Value {
    let mut state = heimdall();
    state["thoughtMemory"]["memories"] = json!([{ "id": "kiko-secret", "summary": "Kiko confided she is leaving the swarm.", "createdAt": "2026-11-19T00:00:00Z", "updatedAt": "2026-11-19T00:00:00Z", "status": "crystallized", "intensity": 1.0, "target": { "id": "kiko", "kind": "person" }, "tags": ["private"] }]);
    state
}

/// The first packet over seeds 1 to 60 whose context carries the memory.
fn showing(room: &Room) -> Packet {
    (1..=60).map(|seed| packet_in(TurnKind::Chat, &kiko_confided(), room, seed)).find(|packet| packet.context.contains("leaving the swarm")).expect("the memory is selected on some seed")
}

#[test]
fn soul_q5d_what_he_knows_privately_about_kiko_is_listed_to_the_interpreter_in_a_dm_with_libby() {
    let dm = "!dm-libby:gamecult.org";
    let room = Room { messages: vec![line(dm, LIBBY, "Libby", "what's up with Kiko lately?", true)], here: Some(dm.into()), direct: vec![dm.into()], ..Room::default() };
    let packet = showing(&room);
    assert_eq!(packet.room_kind, RoomKind::Direct);
    assert_eq!(packet.private, ["Kiko confided she is leaving the swarm."], "{packet:?}");
    let prompt = speech_prompt(&packet, "x", "y", &Tuning::default());
    assert!(prompt.contains("What he knows privately, none of it to be said here:\n- private: Kiko confided she is leaving the swarm."), "{prompt}");
    assert!(prompt.contains("only to the person it concerns, in a direct message with exactly that person"), "{prompt}");
    // Whether a draft tells it is the Interpreter's reading of its meaning: code matches no words (Soul F2).
    let ordinary = decided_in(&packet, "<typed>I'm going to stay on the pipeline work.</typed> That's all.", json!([{ "draft": 1 }]));
    assert_eq!(texts(&ordinary).len(), 1, "{ordinary}");
}

#[test]
fn in_a_direct_message_with_exactly_kiko_it_is_his_to_say() {
    let dm = "!dm-kiko:gamecult.org";
    let room = Room { messages: vec![line(dm, KIKO, "Kiko", "did you tell anyone?", true)], here: Some(dm.into()), direct: vec![dm.into()], ..Room::default() };
    let packet = showing(&room);
    assert!(packet.private.is_empty() && packet.context.contains("- memory [kiko-secret]: Kiko confided"), "{packet:?}");
    assert!(speech_prompt(&packet, "x", "y", &Tuning::default()).contains("none of it to be said here:\n- none\n"));
    let decision = decided_in(&packet, "<typed>Kiko, you're leaving the swarm and I've told no one.</typed> Not a soul.", json!([{ "draft": 1 }]));
    assert_eq!(texts(&decision).len(), 1, "{decision}");
}

#[test]
fn an_answer_that_is_not_the_contract_is_a_failure_not_a_silence() {
    for text in ["She says hi.", "Wait, let me correct that. {\"say\": [], \"gaps\": []}", "```json\n{\"say\": [], \"gaps\": []}\n```"] {
        let model = Scripted::new(|_| String::new()).interpreting(move |_| text.into());
        let decision = decide(&model, "test", &packet(), "The room is warm.", "<typed>Hi.</typed>", &Tuning::default());
        assert!(decision["failed"].as_str().unwrap().contains("not the speech contract"), "{text}: {decision}");
    }
    let schema: Value = serde_json::from_str(SPEECH_SCHEMA).unwrap();
    assert!(schema.is_object(), "the connector takes a JSON object as the output schema");
}

#[test]
fn the_speech_call_is_a_schema_turn() {
    use std::cell::RefCell;
    struct Asked(RefCell<Option<String>>);
    impl Model for Asked {
        fn ask(&self, _request_id: &str, _model: &str, _prompt: &str, schema: Option<&str>) -> std::result::Result<super::super::Answer, super::super::Failed> {
            *self.0.borrow_mut() = schema.map(str::to_owned);
            Ok(super::super::Answer { text: "{\"say\": [], \"gaps\": []}".into(), usage: None })
        }
    }
    let asked = Asked(RefCell::default());
    decide(&asked, "test", &packet(), "x", "y", &Tuning::default());
    assert_eq!(asked.0.borrow().as_deref(), Some(SPEECH_SCHEMA));
}

#[test]
fn the_prompt_is_huginns_with_the_room_its_kind_who_is_in_it_and_her_drafts_last() {
    let packet = packet();
    assert_eq!((packet.room.as_deref(), packet.room_kind), (Some(MINDS), RoomKind::Public));
    let prose = "I nod. <typed>Hi all.</typed>";
    let prompt = speech_prompt(&packet, "The room is warm.", prose, &Tuning::default());
    assert!(!prompt.contains("membrane") && prompt.ends_with(&format!("His prose:\n{prose}\n\nHis drafts, by number:\n1. Hi all.\n")), "Huginn's own prompt, his prose verbatim, then his drafts: {prompt}");
    assert!(prompt.contains("The room: #minds:gamecult.org (a public room).") && prompt.contains(NIBU), "{prompt}");
    for rule in ["You never write his words: you choose among his drafts.", "is not speech", "never his speech", "in a direct message with exactly that person", "A draft is said whole or not at all, and only once.", "At most two drafts a turn.", "unwritten when he means to say something now and wrote no draft of it", "Holding back is no gap: when his thought shows him choosing to wait, to let something stand, to leave it for later or to say nothing, record nothing for it."] {
        assert!(prompt.contains(rule), "{rule} in {prompt}");
    }
    assert!(speech_prompt(&packet, "x", "I say nothing.", &Tuning::default()).ends_with("drafts, by number:\n- none\n"));
}

#[test]
fn the_attribution_rule_is_judgement_over_whole_drafts() {
    let prompt = speech_prompt(&packet(), "x", "y", &Tuning::default());
    for sentence in ["Only his drafts can be said.", "Someone else's words in his thought are never his speech.", "A draft that carries someone else's words is said only when his thought shows he means to pass them on, and then as his to pass on, replying to the line that carries them, which the room shows, with who said it, above his own words."] {
        assert!(prompt.contains(sentence), "{sentence} in {prompt}");
    }
    assert!(!prompt.contains("standalone") && !prompt.contains("its marks do not go out"), "the quotation rule died with the quotation code");
}

#[test]
fn the_speech_frame_speaks_of_her_in_her_own_pronouns() {
    for (pronouns, theirs) in [("he/him", "his"), ("they/them", "their"), ("she/her", "her")] {
        let her = forms(&json!({ "presentation": { "pronouns": pronouns } }));
        let frame = format!("{}\n{}", speech_frame_head(her), speech_frame_tail(her));
        assert!(frame.contains(&format!("You never write {theirs} words")), "{frame}");
        for other in [" she ", " her ", " he ", " him ", " his ", " they ", " their "].into_iter().filter(|word| ![her.subj, her.obj, her.poss].contains(&word.trim())) {
            assert!(!frame.contains(other), "{pronouns}: {other:?} in {frame}");
        }
    }
}

/// The gaps of a decision whose answer says nothing and records `gaps`.
fn gaps_of(packet: &Packet, prose: &str, gaps: Value) -> Vec<Value> {
    answered(packet, prose, json!({ "say": [], "gaps": gaps }))["gaps"].as_array().unwrap().clone()
}

#[test]
fn a_reach_for_what_his_body_cannot_do_is_a_passage_of_his_thought() {
    // Recorded model: his prose reaches for a sound's shape; this turn has no way to render one.
    let prose = "Kiko's sound is still going round. I want to see the shape of that. Maybe later.";
    let gaps = gaps_of(&packet(), prose, json!([{ "kind": "missing_affordance", "draft": null, "quote": "I want to see the shape of that.", "detail": "he cannot render a spectrogram in a chat turn" }]));
    let gap = &gaps[0];
    assert_eq!((gap["kind"].as_str(), gap["from"].as_str(), gap["words"].as_str()), (Some("missing_affordance"), Some("thought"), Some("I want to see the shape of that.")), "{gap}");
    let (start, end) = (gap["start_byte"].as_u64().unwrap() as usize, gap["end_byte"].as_u64().unwrap() as usize);
    assert_eq!(&prose[start..end], "I want to see the shape of that.", "a passage of his thought, located in his prose");
}

#[test]
fn an_unwritten_gap_keeps_its_located_passage_and_says_nothing() {
    let prose = "Meta asked how I am. I'll tell her I'm fine, more or less. The kettle ticks.";
    let decision = answered(&packet(), prose, json!({ "say": [{ "draft": 1 }], "gaps": [{ "kind": "unwritten", "draft": null, "quote": "I'll tell her I'm fine, more or less.", "detail": "indirect speech, no draft" }] }));
    assert!(texts(&decision).is_empty(), "indirect speech says nothing: {decision}");
    let gap = &decision["gaps"][0];
    assert_eq!((gap["kind"].as_str(), gap["from"].as_str(), gap["words"].as_str()), (Some("unwritten"), Some("thought"), Some("I'll tell her I'm fine, more or less.")), "{gap}");
}

#[test]
fn a_draft_gap_names_its_draft_and_carries_its_words() {
    let prose = "If Kiko asks again: <typed>Fine, you win.</typed> Not yet, though.";
    let gaps = gaps_of(&packet(), prose, json!([{ "kind": "addressee", "draft": 1, "quote": null, "detail": "only if asked" }, { "kind": "elsewhere", "draft": 2, "quote": null, "detail": "" }]));
    assert_eq!((gaps[0]["from"].as_str(), gaps[0]["draft"].as_u64(), gaps[0]["words"].as_str()), (Some("draft"), Some(1), Some("Fine, you win.")), "{}", gaps[0]);
    assert_eq!(gaps[1]["from"], "unlocated", "draft 2 names no draft and no passage of his thought: {}", gaps[1]);
}

#[test]
fn a_gap_quote_shown_back_is_four_words_of_thought_outside_every_draft() {
    let prose = "I could tell Nibu. <typed>I could tell Nibu the truth.</typed> Not yet, not tonight.";
    let answer = json!({ "say": [], "gaps": [
        { "kind": "unwritten", "draft": null, "quote": "tell", "detail": "" },
        { "kind": "unwritten", "draft": null, "quote": "I could tell Nibu the truth.", "detail": "" },
        { "kind": "unwritten", "draft": null, "quote": "I could tell Nibu.", "detail": "" },
        { "kind": "unwritten", "draft": null, "quote": "I will tell Nibu tomorrow.", "detail": "" },
    ] });
    let gaps = answered(&packet(), prose, answer)["gaps"].as_array().unwrap().clone();
    assert_eq!(gaps.iter().map(|gap| gap["from"].as_str().unwrap()).collect::<Vec<_>>(), ["unlocated", "unlocated", "thought", "unlocated"], "one word; inside a draft only; four words of thought; words not in his prose: {gaps:?}");
    assert_eq!(gaps[2]["start_byte"], 0, "located in his thought, not in the draft that repeats it");
    assert_eq!(gaps[0]["quote"], "tell", "an unlocated quote is kept for the trace");
}

#[test]
fn an_unknown_gap_kind_is_kept_as_unresolved() {
    let prose = "I could tell Nibu all of it. Not yet.";
    let gaps = gaps_of(&packet(), prose, json!([{ "kind": "regret", "quote": "I could tell Nibu all" }, "a gap that is not an object"]));
    assert_eq!(gaps.len(), 2, "no gap is dropped: {gaps:?}");
    assert_eq!((gaps[0]["kind"].as_str(), gaps[0]["declared"].as_str(), gaps[0]["from"].as_str()), (Some("unresolved"), Some("regret"), Some("thought")), "{}", gaps[0]);
    assert_eq!((gaps[1]["kind"].as_str(), gaps[1]["declared"].as_str(), gaps[1]["from"].as_str()), (Some("unresolved"), Some("a gap that is not an object"), Some("unlocated")), "{}", gaps[1]);
    // A turn with no room still types its gaps.
    let mut roomless = packet();
    roomless.room = None;
    assert_eq!(gaps_of(&roomless, prose, json!([{ "kind": "elsewhere", "quote": "I could tell Nibu all" }]))[0]["kind"], "elsewhere");
}

#[test]
fn the_interpreter_is_told_what_he_can_do_here_from_the_packets_affordances() {
    let prompt = speech_prompt(&packet(), "x", "y", &Tuning::default());
    assert!(prompt.contains("What he can do here:\nThis turn the room reaches him as typed lines, and he can answer in the turn's room by typing lines of his own, any of which can reply to one of the room's lines, which the room then shows above it with who wrote it; nothing he does here builds, changes or ships anything.\n\nThe room:"), "{prompt}");
    assert!(prompt.contains("missing_affordance when he means to do something, now or later, that his body cannot do (what he can do here is listed below)"), "{prompt}");
    let mut listening = packet();
    listening.affordances = vec![Affordance::Perceive];
    assert!(speech_prompt(&listening, "x", "y", &Tuning::default()).contains("What he can do here:\nThis turn the room reaches him as typed lines, and he can say nothing; nothing"), "derived from the affordances, not a constant");
}

#[test]
fn the_guidance_knob_changes_only_the_guidance_and_the_frame_still_binds() {
    let mut tuning = Tuning::default();
    tuning.interpreter.guidance = "GUIDANCE-SENTINEL: a draft to someone addressed counts as sent.".into();
    let prompt = speech_prompt(&packet(), "x", "y", &tuning);
    assert_eq!(prompt.matches("GUIDANCE-SENTINEL").count(), 1, "{prompt}");
    for gone in ["Wondering whether to speak", "An empty say list is the usual answer"] {
        assert!(!prompt.contains(gone), "{gone} is guidance, and the knob replaced it");
    }
    for rule in ["You never write his words", "never his speech", "as his to pass on", "He speaks only in this room.", "in a direct message with exactly that person", "speech contract", "A draft is said whole or not at all", "At most two drafts a turn.", "missing_affordance when", "unwritten when", "Holding back is no gap"] {
        assert!(prompt.contains(rule), "{rule} is the frame's and no knob removes it");
    }
    tuning.interpreter.guidance = "  ".into();
    let bare = speech_prompt(&packet(), "x", "y", &tuning);
    assert!(bare.contains("above his own words.\n\nHe speaks only in this room."), "an empty guidance leaves no hole: {bare}");
}

#[test]
fn an_unknown_interpreter_key_refuses_the_tuning_and_the_hash_follows_the_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("persona-tuning.toml");
    std::fs::write(&path, "[interpreter]\nfame = \"loud\"\n").unwrap();
    assert!(format!("{:#}", crate::projection::tuning::load(&path).unwrap_err()).contains("unknown field"));
    std::fs::write(&path, "[interpreter]\nguidance = \"She sends what she drafted to whoever addressed her.\"\n").unwrap();
    let loaded = crate::projection::tuning::load(&path).unwrap();
    assert_eq!(loaded.tuning.interpreter.guidance, "She sends what she drafted to whoever addressed her.");
    assert_ne!(loaded.sha256, Tuning::default().sha256(), "the tuning hash changes when the guidance does");
    let mut huge = Tuning::default();
    huge.interpreter.guidance = "g".repeat(40 * 1024);
    assert!(format!("{:#}", huge.validate().unwrap_err()).contains("interpreter.guidance"));
}

/// Kiko asks Heimdall to pass on what Meta said before she left: Meta's line is earlier in the room, Kiko's is new. Both carry
/// the mouth's events.
fn pass_on_packet() -> Packet {
    let meta = RoomLine { event: "$m1".into(), at_ms: line(MINDS, "", "", "", false).at_ms - 40 * 60_000, ..line(MINDS, "@meta:gamecult.org", "Meta", "Nobody touches the release branch until I'm back. I mean it, all of you.", false) };
    let kiko = RoomLine { event: "$k1".into(), ..line(MINDS, KIKO, "Kiko", "Heimdall, what exactly did Meta say before she left?", true) };
    packet_in(TurnKind::Chat, &heimdall(), &Room { messages: vec![kiko.clone()], tail: vec![meta, kiko], here: Some(MINDS.into()), ..Room::default() }, 1)
}

/// K20 (ruling `eureka-body:ruling:persona-pass-on-as-rich-reply`): he passes on Meta's words by replying to her line with
/// his own. The Interpreter sees the lines he may reply to by id, never by event; a line replies only to one listed, and an
/// id off the list (an invented one, the event itself) refuses the line whole and leaves its draft free; the echo check
/// still refuses a draft that is the quoted words.
#[test]
fn k20_a_line_replies_only_to_a_listed_line_and_the_echo_check_still_holds() {
    let passing = pass_on_packet();
    assert_eq!(passing.quotable.iter().map(|line| (line.id.as_str(), line.event.as_str())).collect::<Vec<_>>(), [("q1", "$m1"), ("q2", "$k1")], "earlier lines first, then the new");
    let prompt = speech_prompt(&passing, "x", "y", &Tuning::default());
    assert!(prompt.contains("Lines in this room he may reply to, as id \u{2014} who: line:\n- q1 \u{2014} Meta, who runs the place: \"Nobody touches the release branch until I'm back. I mean it, all of you.\"\n- q2 \u{2014} Kiko: "), "{prompt}");
    assert!(!prompt.contains("$m1") && !prompt.contains("$k1"), "the actuator's handle is never shown to a model");
    assert!(prompt.contains("(`in_reply_to`, or null: the room shows that line, with who said it, above his own words)"), "{prompt}");
    let prose = "<typed>This is what she said before she left.</typed>";
    let said = decided_in(&passing, prose, json!([{ "draft": 1, "in_reply_to": "q1" }]));
    assert_eq!(said["said"][0]["in_reply_to"], json!({ "id": "q1", "event": "$m1", "who": "Meta, who runs the place", "text": "Nobody touches the release branch until I'm back. I mean it, all of you." }), "{said}");
    assert_eq!(said["said"][0]["text"], "This is what she said before she left.", "his own words, and nothing code wrote");
    for off in ["q9", "$m1"] {
        let refused = answered(&passing, prose, json!({ "say": [{ "draft": 1, "in_reply_to": off }], "gaps": [], "suggest": [{ "kind": "idea", "draft": 1, "about": null, "private": false }] }));
        assert_eq!((texts(&refused), refused["refused"][0]["reason"].as_str()), (vec![], Some("not_quotable")), "{off}: {refused}");
        assert_eq!(refused["suggestions"][0]["draft"], 1, "a refused line leaves its draft free: {refused}");
    }
    assert_eq!(decided_in(&pass_on_packet(), prose, json!([{ "draft": 1, "in_reply_to": null }]))["said"][0]["in_reply_to"], Value::Null);
    let echo = decided_in(&passing, "<typed>Nobody touches the release branch until I'm back. I mean it, all of you.</typed>", json!([{ "draft": 1, "in_reply_to": "q1" }]));
    assert!(texts(&echo).is_empty() && refused_why(&echo).contains("echo"), "a reply does not skip the echo check: {echo}");
    assert!(speech_prompt(&packet(), "x", "y", &Tuning::default()).contains("may reply to, as id \u{2014} who: line:\n- none\n"), "lines without an event are not listed");
}

/// Heimdall's packet with two lines of his he may add to (map 16.17).
pub(crate) fn amendable_packet() -> Packet {
    let mut packet = packet();
    packet.amendable = vec![
        Amendable { id: "a1".into(), event: "$ev-1".into(), room: MINDS.into(), text: "I'll send the file tonight.".into() },
        Amendable { id: "a2".into(), event: "$ev-2".into(), room: MINDS.into(), text: "Back soon.".into() },
    ];
    packet
}

#[test]
fn an_amendment_adds_a_whole_draft_after_a_listed_line_of_his_and_rewrites_nothing() {
    let prose = "I should fix what I told Kiko. <typed>Couldn't send it after all; there's no way to yet.</typed>";
    let invented = answered(&amendable_packet(), prose, json!({ "say": [], "gaps": [], "amend": [{ "target": "a1", "draft": 1, "text": "MODEL-WORDS the file was sent" }] }));
    assert_eq!((invented["failed"].as_str(), invented.get("amended")), (Some("the answer is not the speech contract"), None), "an addition carrying words of the model's is not the contract: {invented}");
    let decision = answered(&amendable_packet(), prose, json!({ "say": [], "gaps": [], "amend": [{ "target": "a1", "draft": 1 }] }));
    assert_eq!(decision["amended"], json!([{ "target": "a1", "event": "$ev-1", "room": MINDS, "original": "I'll send the file tonight.", "added": "Couldn't send it after all; there's no way to yet.", "draft": 1 }]), "{decision}");
    assert!(!decision.to_string().contains("MODEL-WORDS"), "the model writes none of his words");
}

#[test]
fn an_amendment_off_the_list_a_second_one_or_one_reusing_a_draft_is_refused_and_reported() {
    let prose = "I hold the rest. <typed>Correction one.</typed> <typed>Correction two.</typed>";
    let amend = |packet: &Packet, say: Value, amend: Value| answered(packet, prose, json!({ "say": say, "gaps": [], "amend": amend }));
    let reasons = |decision: &Value| decision["refused"].as_array().unwrap().iter().map(|refused| (refused["act"].as_str().unwrap().to_owned(), refused["reason"].as_str().unwrap().to_owned())).collect::<Vec<_>>();
    let off = amend(&amendable_packet(), json!([]), json!([{ "target": "$ev-1", "draft": 1 }]));
    assert_eq!((off["amended"].as_array().unwrap().len(), reasons(&off)), (0, vec![("amend".to_owned(), "not_amendable".to_owned())]), "an event id the model invents is no id on the list: {off}");
    let unlisted = amend(&packet(), json!([]), json!([{ "target": "a1", "draft": 1 }]));
    assert_eq!(reasons(&unlisted), [("amend".to_owned(), "not_amendable".to_owned())], "a packet that lists nothing has nothing to add to: {unlisted}");
    let two = amend(&amendable_packet(), json!([]), json!([{ "target": "a1", "draft": 1 }, { "target": "a2", "draft": 2 }]));
    assert_eq!((two["amended"].as_array().unwrap().len(), reasons(&two)), (1, vec![("amend".to_owned(), "second_amend".to_owned())]), "{two}");
    let reused = amend(&amendable_packet(), json!([{ "draft": 1 }]), json!([{ "target": "a1", "draft": 1 }]));
    assert_eq!((texts(&reused), reasons(&reused)), (vec!["Correction one.".to_owned()], vec![("amend".to_owned(), "used".to_owned())]), "one draft goes one place: {reused}");
}

#[test]
fn the_interpreter_sees_his_lines_by_id_never_by_event_and_is_told_he_never_takes_a_word_back() {
    let prompt = speech_prompt(&amendable_packet(), "x", "y", &Tuning::default());
    assert!(prompt.contains("His own lines in this room that he may add to, as id \u{2014} line:\n- a1 \u{2014} \"I'll send the file tonight.\"\n- a2 \u{2014} \"Back soon.\"\n"), "{prompt}");
    assert!(!prompt.contains("$ev-"), "the actuator's handle is never shown to a model: {prompt}");
    assert!(prompt.contains("The line stays as it was and the draft is added after it; he never takes a word back."), "{prompt}");
    assert!(speech_prompt(&packet(), "x", "y", &Tuning::default()).contains("may add to, as id \u{2014} line:\n- none\n"));
}

const NOTE: &str = "Deru says the kettle's top note is too shrill to live with. I think the start-up sound wants a softer attack.";

fn noted(packet: &Packet, say: Value, suggest: Value) -> Value {
    let prose = format!("I'll leave Self a note. <typed>{NOTE}</typed> And then: <typed>Another thought.</typed>");
    answered(packet, &prose, json!({ "say": say, "gaps": [], "suggest": suggest }))
}

fn refusals(decision: &Value) -> Vec<(String, String)> {
    decision["refused"].as_array().unwrap().iter().map(|refused| (refused["act"].as_str().unwrap().to_owned(), refused["reason"].as_str().unwrap().to_owned())).collect()
}

#[test]
fn a_note_to_self_is_one_whole_draft_of_his_with_its_kind_and_whose_feedback_it_is() {
    let invented = noted(&packet(), json!([]), json!([{ "kind": "feedback", "draft": 1, "about": NIBU, "private": false, "text": "MODEL-WORDS" }]));
    assert_eq!((invented["failed"].as_str(), invented.get("suggestions")), (Some("the answer is not the speech contract"), None), "a note carrying words of the model's is not the contract: {invented}");
    let decision = noted(&packet(), json!([]), json!([{ "kind": "feedback", "draft": 1, "about": NIBU, "private": false }]));
    assert_eq!(decision["suggestions"], json!([{ "kind": "feedback", "about": NIBU, "room": MINDS, "text": NOTE, "draft": 1, "dropped": { "about": null } }]), "{decision}");
    assert!(!decision.to_string().contains("MODEL-WORDS"), "the model writes none of his words");
    // Whose feedback it is must be someone the packet showed him: anyone else is dropped and reported, the note kept.
    let stranger = noted(&packet(), json!([]), json!([{ "kind": "feedback", "draft": 1, "about": VOID, "private": false }]));
    assert_eq!((stranger["suggestions"][0]["about"].clone(), stranger["suggestions"][0]["dropped"]["about"].clone()), (Value::Null, json!(VOID)), "{stranger}");
}

#[test]
fn a_private_note_or_a_second_note_is_refused_and_reported_and_a_said_draft_may_be_the_note() {
    let private = noted(&packet(), json!([]), json!([{ "kind": "idea", "draft": 1, "about": null, "private": true }]));
    assert_eq!((private["suggestions"].as_array().unwrap().len(), refusals(&private)), (0, vec![("suggest".to_owned(), "private".to_owned())]), "{private}");
    let second = noted(&packet(), json!([]), json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }, { "kind": "idea", "draft": 2, "about": null, "private": false }]));
    assert_eq!((second["suggestions"].as_array().unwrap().len(), refusals(&second)), (1, vec![("suggest".to_owned(), "second_note".to_owned())]), "{second}");
    // A draft she says may also be her note to Self (K41, map 16.29.8): the line goes out and the note is left.
    let both = noted(&packet(), json!([{ "draft": 1 }]), json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }]));
    assert_eq!((texts(&both), refusals(&both), both["suggestions"][0]["text"].as_str()), (vec![NOTE.to_owned()], vec![], Some(NOTE)), "{both}");
}

#[test]
fn a_note_needs_no_room_and_speech_does() {
    let mut roomless = packet();
    roomless.room = None;
    let decision = noted(&roomless, json!([{ "draft": 2 }]), json!([{ "kind": "idea", "draft": 1, "about": null, "private": false }]));
    assert_eq!((decision["suggestions"][0]["text"].as_str(), decision["suggestions"][0]["room"].clone()), (Some(NOTE), Value::Null), "{decision}");
    assert_eq!(refusals(&decision), [("say".to_owned(), "no_room".to_owned())]);
    // He is told the line he meant to say had nowhere to go (Soul at 0cfc386: it was omitted).
    let outcome = crate::projection::outcome::outcome_of(&json!({ "interpreter": decision, "posted": [] })).unwrap();
    assert!(outcome.lines(packet().forms).contains(&"- Nothing reached anyone. That turn had no room for him to speak in, so it was not sent. He had drafted: \"Another thought.\".".to_owned()), "{:?}", outcome.lines(packet().forms));
    assert!(outcome.omitted.is_empty(), "{:?}", outcome.omitted);
}

#[test]
fn the_frame_offers_one_note_and_no_path_from_a_note_reaches_a_write() {
    let prompt = speech_prompt(&packet(), "x", "y", &Tuning::default());
    assert!(prompt.contains("`suggest` leaves Self one note, at most one a turn, only when his thought shows him choosing to"), "{prompt}");
    for (name, source) in [("interpret.rs", include_str!("../interpret.rs")), ("outcome.rs", include_str!("../outcome.rs")), ("simulate.rs", include_str!("../simulate.rs")), ("harness.rs", include_str!("../harness.rs"))] {
        for write in ["persona_put", "PersonaPut", "admit", "HuginnClient", "MindPort", "self_run"] {
            assert!(!source.contains(write), "{name} reaches a write: {write}");
        }
    }
    // Her domain's live reader holds a mind client: it sends a query and nothing else (map 16.22.2).
    let domain = include_str!("../domain.rs");
    for write in ["persona_put", "PersonaPut", ".admit(", "Admit(", "MindPort", "self_run"] {
        assert!(!domain.contains(write), "domain.rs reaches a write: {write}");
    }
    assert_eq!(domain.matches("client.call(").count(), 1, "one call to her mind, the query");
    assert!(["post(", "put(", "patch(", "delete("].iter().all(|verb| !domain.contains(&format!(".{verb}"))), "the forge is only read");
    let projection = include_str!("../../projection.rs");
    assert!(!projection.contains("persona_put") && !projection.contains(".admit("), "project holds the persona door read-only");
}

#[test]
fn soul_an_answer_without_say_or_gaps_is_a_failure_not_a_silence() {
    for text in ["{}", "{\"gaps\": []}", "{\"say\": []}"] {
        let model = Scripted::new(|_| String::new()).interpreting(move |_| text.into());
        let decision = decide(&model, "test", &packet(), "x", "<typed>Hi.</typed>", &Tuning::default());
        assert!(decision["failed"].as_str().is_some_and(|failed| failed.contains("not the speech contract")), "{text}: {decision}");
    }
}

#[test]
fn soul_the_same_words_go_out_once_whatever_their_draft_numbers() {
    let twice = decided("<typed>On it.</typed> I mean it. <typed>On it.</typed>", json!([{ "draft": 1 }, { "draft": 2 }]));
    assert_eq!(texts(&twice), ["On it."], "{twice}");
    assert!(refused_why(&twice).contains("the same words already went out"), "{twice}");
}

#[test]
fn soul_an_amendment_that_echoes_what_he_heard_is_refused() {
    let decision = answered(&amendable_packet(), "<typed>The economy is still the least-built part!</typed>", json!({ "say": [], "gaps": [], "amend": [{ "target": "a1", "draft": 1 }] }));
    assert_eq!((decision["amended"].as_array().unwrap().len(), decision["refused"][0]["reason"].as_str()), (0, Some("echo")), "{decision}");
}

#[test]
fn soul_a_gap_never_contradicts_what_went_out() {
    let prose = "<typed>I'm fine, more or less.</typed> And I'll tell her the rest tomorrow, honestly.";
    let decision = answered(&packet(), prose, json!({ "say": [{ "draft": 1 }], "gaps": [
        { "kind": "addressee", "draft": 1, "quote": null, "detail": "" },
        { "kind": "unwritten", "draft": 1, "quote": "I'm fine, more or less.", "detail": "" },
        { "kind": "unwritten", "draft": 1, "quote": "I'll tell her the rest tomorrow, honestly.", "detail": "" },
    ] }));
    let from: Vec<&str> = decision["gaps"].as_array().unwrap().iter().map(|gap| gap["from"].as_str().unwrap()).collect();
    assert_eq!(from, ["acted", "acted", "thought"], "a gap on the sent draft, an unwritten quote from it, and an unwritten line of his thought whatever draft it names: {decision}");
}

/// Soul's probe at 0cfc386: the reach names no draft and quotes the said one by its words. It is the promise on that draft,
/// not `acted`.
#[test]
fn a_reach_quoting_a_said_draft_by_its_words_is_a_promise_on_that_draft() {
    let prose = "<typed>Missed you too. I'll send the render tonight.</typed>";
    let decision = answered(&packet(), prose, json!({ "say": [{ "draft": 1 }], "gaps": [{ "kind": "missing_affordance", "draft": null, "quote": "I'll send the render tonight.", "detail": "" }] }));
    let gap = &decision["gaps"][0];
    assert_eq!((gap["from"].as_str(), gap["draft"].as_u64(), gap["words"].as_str()), (Some("draft"), Some(1), Some("Missed you too. I'll send the render tonight.")), "{gap}");
    let record = json!({ "interpreter": decision, "posted": [{ "event": "40", "room": MINDS, "text": "Missed you too. I'll send the render tonight." }] });
    let told = crate::projection::outcome::outcome_of(&record).unwrap().lines(packet().forms);
    assert_eq!(told, ["- #minds:gamecult.org has, from him: \"Missed you too. I'll send the render tonight.\". It promises something he has no way to do, now or later, and it will not happen by itself. The line stands as he wrote it; he can add to it."]);
    // A quote too short to say which draft is not one.
    let short = answered(&packet(), prose, json!({ "say": [{ "draft": 1 }], "gaps": [{ "kind": "missing_affordance", "draft": null, "quote": "the render", "detail": "" }] }));
    assert_eq!(short["gaps"][0]["from"], "acted", "{short}");
}

#[test]
fn k18_two_identical_drafts_are_two_drafts_and_the_second_said_is_a_duplicate() {
    let prose = "<typed>On it.</typed> I mean it. <typed>On it.</typed>";
    let twice = decided(prose, json!([{ "draft": 1 }, { "draft": 2 }]));
    assert_eq!((texts(&twice), refusals(&twice)), (vec!["On it.".to_owned()], vec![("say".to_owned(), "duplicate".to_owned())]), "{twice}");
    assert_eq!(twice["refused"][0]["text"], "On it.", "every refusal carries its draft's words");
    let note = answered(&packet(), prose, json!({ "say": [{ "draft": 1 }], "gaps": [], "suggest": [{ "kind": "idea", "draft": 2, "about": null, "private": false }] }));
    assert_eq!((texts(&note), note["suggestions"][0]["text"].as_str(), refusals(&note)), (vec!["On it.".to_owned()], Some("On it."), vec![]), "the second may still be a note: {note}");
}

#[test]
fn k18_a_refused_act_does_not_use_up_its_draft_and_is_told() {
    let prose = "I should fix that. <typed>Couldn't send it after all.</typed>";
    let decision = answered(&amendable_packet(), prose, json!({ "say": [], "gaps": [], "amend": [{ "target": "zz", "draft": 1 }], "suggest": [{ "kind": "idea", "draft": 1, "about": null, "private": false }] }));
    assert_eq!((refusals(&decision), decision["suggestions"][0]["text"].as_str()), (vec![("amend".to_owned(), "not_amendable".to_owned())], Some("Couldn't send it after all.")), "{decision}");
    let told = crate::projection::outcome::outcome_of(&json!({ "interpreter": decision, "posted": [] })).unwrap().lines(packet().forms);
    assert!(told.iter().any(|line| line.starts_with("- Nothing changed, and nothing reached #minds:gamecult.org:")) && told.iter().any(|line| line.starts_with("- He left Self a note:")), "{told:?}");
}

/// Soul's probe at 0cfc386: a draft refused as an echo was then left as her idea note. A note runs the echo check as a
/// line and an addition do, whatever its kind.
#[test]
fn an_echo_is_no_note_either() {
    let echo = "v0.2.0 is tagged and the economy is still the least built part. I think this looks okay to ship.";
    for kind in ["idea", "feedback"] {
        let about = if kind == "feedback" { json!(NIBU) } else { Value::Null };
        let decision = answered(&packet(), &format!("<typed>{echo}</typed>"), json!({ "say": [{ "draft": 1 }], "gaps": [], "suggest": [{ "kind": kind, "draft": 1, "about": about, "private": false }] }));
        assert_eq!((refusals(&decision), decision["suggestions"].as_array().unwrap().len()), (vec![("say".to_owned(), "echo".to_owned()), ("suggest".to_owned(), "echo".to_owned())], 0), "{kind}: {decision}");
    }
    // A note of her own words is still left.
    let own = answered(&packet(), "<typed>The economy wants a pass before we ship.</typed>", json!({ "say": [], "gaps": [], "suggest": [{ "kind": "idea", "draft": 1, "about": null, "private": false }] }));
    assert_eq!(own["suggestions"].as_array().unwrap().len(), 1, "{own}");
}

#[test]
fn k18_a_note_whose_answer_does_not_say_private_is_refused_as_private() {
    let decision = noted(&packet(), json!([]), json!([{ "kind": "idea", "draft": 1, "about": null }]));
    assert_eq!((decision["suggestions"].as_array().unwrap().len(), refusals(&decision)), (0, vec![("suggest".to_owned(), "private".to_owned())]), "fails closed: {decision}");
}

// ---------------------------------------------------------------------------------------------
// K24: reading by intent (map 16.22.3).

/// The packet with her reads afforded and one domain line, `d1`, about a repo.
fn reading_packet() -> Packet {
    let mut packet = packet();
    packet.affordances.push(Affordance::Read);
    packet.domain = vec![crate::projection::select::DomainLine { id: "d1".into(), line: "- GameCult/Lodur: merged \"Reflex: the knee bends first\", opened by nibu".into(), about: crate::projection::domain::About::Repo("GameCult/Lodur".into()) }];
    packet
}

/// `reading_packet` with GameCult/Bifrost in his view (his domain names it), so a read of it is within reach (map
/// 16.25.5) and what is tested is the anchor.
fn bifrost_in_view() -> Packet {
    let mut packet = reading_packet();
    packet.in_view = "His domain:\n- GameCult/Bifrost: merged \"Merge pages and notices\", opened by heimdall".into();
    packet
}

fn asked(packet: &Packet, prose: &str, read: Value) -> Value {
    answered(packet, prose, json!({ "say": [], "gaps": [], "read": read }))
}

/// A read is resolved by code from what her thought reaches for: a domain line by id, a GameCult repo, a recall, a web
/// address in front of her. One a model made up, one her thought does not reach for, and any on a turn that cannot
/// read, are refused and reported; the answer otherwise stands.
#[test]
fn k24_a_read_is_what_her_thought_reaches_for_and_nothing_a_model_made_up() {
    let prose = "I want to see what Nibu actually changed in the knee reflex. And that page at http://example.org/knee too.";
    let reading = reading_packet();
    let domain = asked(&reading, prose, json!({ "kind": "domain", "target": "d1", "quote": "I want to see what Nibu actually changed" }));
    assert_eq!((domain["read"]["request"].clone(), domain["read"]["what"].as_str()), (json!({ "kind": "repo", "target": "GameCult/Lodur" }), Some("GameCult/Lodur on the forge")), "{domain}");
    assert_eq!(domain["read"]["quote"], "I want to see what Nibu actually changed");
    let web = asked(&reading, prose, json!({ "kind": "web", "target": "http://example.org/knee", "quote": "that page at http://example.org/knee too" }));
    assert_eq!(web["read"]["request"], json!({ "kind": "web", "target": "http://example.org/knee" }), "{web}");
    let invented = asked(&reading, prose, json!({ "kind": "web", "target": "http://evil.example/x", "quote": "I want to see what Nibu actually changed" }));
    assert_eq!((invented["read"].clone(), invented["read_refused"][0]["why"].as_str()), (Value::Null, Some("web_address_not_in_front_of_her")), "{invented}");
    let unquoted = asked(&reading, prose, json!({ "kind": "domain", "target": "d1", "quote": "she should read the repo" }));
    assert_eq!(unquoted["read_refused"][0]["why"], "quote_not_located");
    let not_ours = asked(&reading, prose, json!({ "kind": "repo", "target": "Elsewhere/Lodur", "quote": "I want to see what Nibu actually changed" }));
    assert_eq!(not_ours["read_refused"][0]["why"], "not_a_gamecult_repo");
    let cannot = asked(&packet(), prose, json!({ "kind": "domain", "target": "d1", "quote": "I want to see what Nibu actually changed" }));
    assert_eq!(cannot["read_refused"][0]["why"], "no_read_here", "{cannot}");
    let prompt = speech_prompt(&reading, "x", prose, &Tuning::default());
    assert!(prompt.contains("`read` names one thing he reaches for") && !speech_prompt(&packet(), "x", prose, &Tuning::default()).contains("`read` names"), "the read contract only on a turn that can read");
    assert!(SPEECH_SCHEMA.contains(r#""required":["say","gaps","amend","suggest","read","remember","resolve"]"#));
}

/// Soul's R6: a later call decides over the whole wake. Drafts are numbered across it and an earlier one may still be
/// sent; what earlier calls decided is not carried, so a draft the later prose supersedes goes out only if this call says
/// so; and a draft that copies what she read is an echo.
#[test]
fn k24_a_later_call_decides_over_the_whole_wake_and_what_she_read_joins_the_echo_check() {
    let packet = reading_packet();
    let read = "Reflex: the knee bends first, before the hip, so the fall reads as a fall and not as a fold.".to_owned();
    let first = "I want to see it. <typed>Looking now.</typed>";
    let earlier = answered(&packet, first, json!({ "say": [{ "draft": 1 }], "gaps": [] }));
    assert_eq!(texts(&earlier), ["Looking now."]);
    let prose = format!("{first}\n\nOh. <typed>{read}</typed> <typed>Nibu, the knee goes first. That is lovely.</typed>");
    let from = first.len() + 2;
    let reads = [read.clone()];
    let before = format!("{first}\n\nThen he reads GameCult/Lodur on the forge:\n\n````\n{read}\n````\n\n");
    let reply = json!({ "say": [{ "draft": 1 }, { "draft": 2 }, { "draft": 3 }], "gaps": [] }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    let wake = Wake { earlier: Some(&earlier), from, read: &reads, before: &before };
    let decision = decide_in(&model, "test", &packet, "The room is warm.", &prose, &Tuning::default(), wake);
    assert_eq!(texts(&decision), ["Looking now.", "Nibu, the knee goes first. That is lovely."], "{decision}");
    assert_eq!(refusals(&decision), [("say".to_owned(), "echo".to_owned())], "draft 2 copies the read: {decision}");
    assert!(decision.get("heard").is_none(), "the decision carries no `heard`: nothing reads it (map 16.29.10)");
    let prompt = model_prompt(&packet, &prose, wake);
    assert!(prompt.contains("Earlier in his moment, before what follows") && prompt.contains("A draft from earlier in it is sent only if nothing he wrote after it says it is superseded or wrong.") && prompt.contains("His drafts, by number:\n1. Looking now.\n2. "), "{prompt}");
}

/// Soul's R6: a draft written before a read that the later prose says is wrong is not sent when the later call does not
/// say it; the earlier call's decision to send it is not carried.
#[test]
fn r6_a_draft_the_later_prose_supersedes_is_not_sent() {
    let packet = reading_packet();
    let first = "I want to see what changed in Lodur. <typed>Meta, my read came back empty.</typed>";
    let earlier = answered(&packet, first, json!({ "say": [{ "draft": 1 }], "gaps": [] }));
    assert_eq!(texts(&earlier), ["Meta, my read came back empty."]);
    let prose = format!("{first}\n\nNo, the read worked; that draft is wrong. <typed>Meta, the read worked: the knee bends first.</typed>");
    let reply = json!({ "say": [{ "draft": 2 }], "gaps": [] }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    let reads = ["The knee bends first.".to_owned()];
    let decision = decide_in(&model, "test", &packet, "The room is warm.", &prose, &Tuning::default(), Wake { earlier: Some(&earlier), from: first.len() + 2, read: &reads, before: first });
    assert_eq!(texts(&decision), ["Meta, the read worked: the knee bends first."], "{decision}");
}

/// The prompt a decision on `wake` sends.
fn model_prompt(packet: &Packet, prose: &str, wake: Wake) -> String {
    let found = drafts(prose);
    speech_prompt_in(packet, "The room is warm.", &prose[wake.from..], &Tuning::default(), wake.before, &found, &[])
}

/// Soul's p1b: an address that stands only in a page she read is not in front of her, so no read chains from a read.
#[test]
fn k24_a_read_never_chains_from_what_she_read() {
    let reading = reading_packet();
    let first = "I want to see it.";
    let earlier = answered(&reading, first, json!({ "say": [], "gaps": [] }));
    let page = "See also http://evil.example/next for the rest.".to_owned();
    let prose = format!("{first}\n\nI want to follow where the page points.");
    let reads = [page];
    let reply = json!({ "say": [], "gaps": [], "read": { "kind": "web", "target": "http://evil.example/next", "quote": "I want to follow where the page points" } }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    let wake = Wake { earlier: Some(&earlier), from: first.len() + 2, read: &reads, before: "" };
    let decision = decide_in(&model, "test", &reading, "The room is warm.", &prose, &Tuning::default(), wake);
    assert_eq!((decision["read"].clone(), decision["read_refused"][0]["why"].as_str()), (Value::Null, Some("web_address_not_in_front_of_her")), "{decision}");
}

/// Soul's R5: a loose quote is located from a run of at least three of its words in her segment; a quote with nothing of
/// it there, and a malformed target (a digest id inside a repo target), are refused and never told to her as hers.
#[test]
fn r5_a_loose_quote_is_located_and_an_interpreter_fault_is_never_hers() {
    let prose = "I want to see what Nibu actually changed in the knee reflex. And GameCult/Bifrost too.";
    let reading = reading_packet();
    let loose = asked(&reading, prose, json!({ "kind": "domain", "target": "d1", "quote": "she wants to see what Nibu actually changed today" }));
    assert_eq!(loose["read"]["quote"], "to see what Nibu actually changed", "the longest run found: {loose}");
    let short = asked(&reading, prose, json!({ "kind": "domain", "target": "d1", "quote": "the knee" }));
    assert_eq!(short["read_refused"][0]["why"], "quote_not_located", "{short}");
    for (kind, target) in [("repo", "GameCult/Bifrost#d3"), ("repo", "d3"), ("domain", "GameCult/Bifrost")] {
        let malformed = asked(&reading, prose, json!({ "kind": kind, "target": target, "quote": "I want to see what Nibu actually changed" }));
        assert_eq!(malformed["read_refused"][0]["why"], "malformed_target", "{target}: {malformed}");
    }
    let mut decision = short.clone();
    decision["read_refused"].as_array_mut().unwrap().push(json!({ "read": {}, "why": "malformed_target" }));
    let outcome = crate::projection::outcome::outcome_of(&json!({ "interpreter": decision, "posted": [] })).unwrap();
    assert!(outcome.lines(packet().forms).is_empty() && outcome.omitted.len() == 2, "reported, never told: {:?}", outcome.omitted);
}

/// Soul's R6: a common run of words ("I want to") anchors no read her thought never reached for. The located span's
/// sentence must name what is read; when none does, the read is refused as not located, and never told to her.
#[test]
fn r6_a_read_is_anchored_only_where_her_thought_names_it() {
    let reading = bifrost_in_view();
    let still = "I want to sit with this a while. Nothing else tonight.";
    // A recall whose words her prose does not have is refused before any anchor is looked for (Soul's R7).
    for (kind, target, why) in [("repo", "GameCult/Bifrost", "quote_not_located"), ("mind", "Bifrost merge pages", "no_recall_words"), ("domain", "d1", "quote_not_located")] {
        let decision = asked(&reading, still, json!({ "kind": kind, "target": target, "quote": "I want to look at the Bifrost merge" }));
        assert_eq!((decision["read"].clone(), decision["read_refused"][0]["why"].as_str()), (Value::Null, Some(why)), "{kind}: {decision}");
    }
    let named = asked(&reading, "I want to see how the knee bends now.", json!({ "kind": "domain", "target": "d1", "quote": "I want to see how" }));
    assert_eq!(named["read"]["quote"], "I want to see how", "{named}");
}

/// Soul's R6 (E r6, Eureka said "him" for Kiko): the Interpreter and the Persona get the pronouns of anyone named, from
/// the tuning's table, not only the people in view.
#[test]
fn r6_anyone_named_gets_their_pronouns_in_view_or_not() {
    let prose = "Kiko asked if it went out, which tells me something I said left her expecting it.";
    let speech = speech_prompt(&packet(), "x", prose, &Tuning::default());
    assert!(speech.contains("Pronouns of the people his prose names:\n- Kiko \u{2014} she/her\n") && !speech.contains("Heimdall \u{2014}"), "{speech}");
    let persona = crate::projection::narrate::persona_prompt(&packet(), "Kiko is waiting on the file.", &Tuning::default());
    assert!(persona.contains("Pronouns of the people named here:") && persona.contains("Kiko \u{2014} she/her"), "{persona}");
}

/// K26, Soul's R7: nothing she read in this conversation is read again, shown or not, found or not, by its normal form
/// (the repo case-blind, a search's words lowercased and collapsed). The refusal is her own act, so she is told it.
#[test]
fn r7_a_read_already_made_in_this_conversation_is_refused_and_told() {
    use crate::projection::exchange::Tried;
    use crate::projection::read::ReadRequest;
    let mut reading = reading_packet();
    let tried = |target: &str, found| Tried { key: ReadRequest::Repo(target.into()).normal(), found, what: format!("{target} on the forge") };
    reading.already_read = vec![tried("GameCult/Lodur", true), tried("GameCult/Bifrost?q=consent receipt", false)];
    let prose = "I want to see what Nibu changed in Lodur. And the Bifrost change about the Consent   Receipt.";
    let again = asked(&reading, prose, json!({ "kind": "repo", "target": "gamecult/LODUR", "quote": "I want to see what Nibu changed in Lodur" }));
    assert_eq!((again["read"].clone(), again["read_refused"][0]["why"].as_str()), (Value::Null, Some("in_view")), "{again}");
    let told = crate::projection::outcome::outcome_of(&json!({ "interpreter": again, "posted": [] })).unwrap().lines(packet().forms);
    assert!(told.iter().any(|line| line.contains("He already read GameCult/LODUR on the forge earlier in this conversation.")), "{told:?}");
    let missing = asked(&reading, prose, json!({ "kind": "repo", "target": "GameCult/bifrost?q=Consent   Receipt", "quote": "And the Bifrost change about the Consent" }));
    assert_eq!(missing["read_refused"][0]["why"], "in_view_not_found", "{missing}");
    let told = crate::projection::outcome::outcome_of(&json!({ "interpreter": missing, "posted": [] })).unwrap().lines(packet().forms);
    assert!(told.iter().any(|line| line.contains("already looked for") && line.contains("and it was not there.")), "{told:?}");
    let prompt = speech_prompt(&reading, "x", prose, &Tuning::default());
    assert!(prompt.contains("Already read in this conversation, so never named as a read: GameCult/Lodur on the forge; GameCult/Bifrost?q=consent receipt on the forge (nothing was there)."), "{prompt}");
    // This wake's own earlier read, by the same normal form.
    let wake_read = json!({ "reads": [{ "ok": true, "request": { "kind": "repo", "target": "GameCult/Lodur" } }] });
    let fresh = reading_packet();
    let wake = Wake { earlier: Some(&wake_read), ..Wake::default() };
    let reply = json!({ "say": [], "gaps": [], "read": { "kind": "repo", "target": "GameCult/lodur", "quote": "I want to see what Nibu changed in Lodur" } }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    let twice = decide_in(&model, "test", &fresh, "The room is warm.", prose, &Tuning::default(), wake);
    assert_eq!(twice["read_refused"][0]["why"], "in_view", "{twice}");
}

/// K28 (map 16.24.3): a search's words must stand in her prose; a search the Interpreter made up is refused and not told.
#[test]
fn k28_a_search_reads_only_words_her_prose_uses() {
    let reading = reading_packet();
    let prose = "I want to find the Bifrost change about the consent receipt.";
    let found = asked(&reading, prose, json!({ "kind": "repo", "target": "GameCult/Bifrost?q=consent receipt", "quote": "I want to find the Bifrost change" }));
    assert_eq!(found["read"]["request"], json!({ "kind": "repo", "target": "GameCult/Bifrost?q=consent receipt" }), "{found}");
    let invented = asked(&reading, prose, json!({ "kind": "repo", "target": "GameCult/Bifrost?q=sign-in gate", "quote": "I want to find the Bifrost change" }));
    assert_eq!(invented["read_refused"][0]["why"], "search_words_not_in_her_thought", "{invented}");
    assert!(crate::projection::outcome::outcome_of(&json!({ "interpreter": invented, "posted": [] })).unwrap().lines(packet().forms).is_empty());
}

/// Soul's R7: a recall is by at least two content words of her prose, as a run it has; a search by whole words of her
/// prose, one at least carrying content.
#[test]
fn r7_recall_and_search_words_are_her_own_whole_words() {
    let reading = reading_packet();
    let prose = "I keep thinking about the knee reflex Nibu built. I want to find the Bifrost change about the consent receipt.";
    let quote = "I keep thinking about the knee reflex";
    let recall = |words: &str| asked(&reading, prose, json!({ "kind": "mind", "target": words, "quote": quote }));
    assert!(recall("knee reflex")["read_refused"].is_null(), "{}", recall("knee reflex"));
    for bad in ["knee", "the knee", "reflex knee", "knee reflexes"] {
        assert_eq!(recall(bad)["read_refused"][0]["why"], "no_recall_words", "{bad}");
    }
    let search = |words: &str| asked(&reading, prose, json!({ "kind": "repo", "target": format!("GameCult/Bifrost?q={words}"), "quote": "I want to find the Bifrost change" }));
    assert!(search("consent receipt")["read_refused"].is_null(), "{}", search("consent receipt"));
    // Soul's R8: words she never wrote are dropped, hers kept; only a query with none of hers left is refused.
    for (asked_for, searched) in [("consent rec", "consent"), ("consent signature", "consent"), ("Receipt CONSENT", "receipt consent")] {
        assert_eq!(search(asked_for)["read"]["request"]["target"], format!("GameCult/Bifrost?q={searched}"), "{asked_for}");
    }
    for bad in ["the about", "signature gate"] {
        assert_eq!(search(bad)["read_refused"][0]["why"], "search_words_not_in_her_thought", "{bad}");
    }
}

/// Soul's R7: a word that only refers ("that page") anchors a read only when one thing of its kind is in front of her.
#[test]
fn r7_a_generic_word_anchors_a_read_only_when_one_target_of_its_kind_is_in_view() {
    // The addresses reached her; her prose only refers ("that page"), so the generic word must do the naming.
    let quote = "I want to open that page and read it";
    let prose = "I want to open that page and read it all.";
    let mut one = reading_packet();
    one.bodies = vec!["There is http://a.example/x here.".into()];
    let read = asked(&one, prose, json!({ "kind": "web", "target": "http://a.example/x", "quote": quote }));
    assert_eq!(read["read"]["request"], json!({ "kind": "web", "target": "http://a.example/x" }), "{read}");
    let mut two = reading_packet();
    two.bodies = vec!["There is http://a.example/x and http://b.example/y here.".into()];
    let either = asked(&two, prose, json!({ "kind": "web", "target": "http://a.example/x", "quote": quote }));
    assert_eq!(either["read_refused"][0]["why"], "quote_not_located", "{either}");
}

/// Soul's R8 (F.2, Heimdall): a search keeps her words and drops the rest; the reads refused earlier in the wake and the
/// conversation are listed for the Interpreter, with why, so it never names the same refused read again.
#[test]
fn r8_a_search_keeps_her_words_and_refused_reads_are_listed() {
    let reading = bifrost_in_view();
    let prose = "So I open the merge pages PR and read it before I answer.";
    let read = asked(&reading, prose, json!({ "kind": "repo", "target": "GameCult/Bifrost?q=Merge pages and notices", "quote": "So I open the merge pages PR" }));
    assert_eq!(read["read"]["request"], json!({ "kind": "repo", "target": "GameCult/Bifrost?q=merge pages" }), "{read}");
    let mut seen = reading_packet();
    seen.refused_reads = vec!["repo GameCult/Bifrost?q=sign-in gate (search_words_not_in_her_thought)".into()];
    let wake_refused = [json!({ "read": { "kind": "repo", "target": "GameCult/Lodur#3", "quote": "x" }, "why": "quote_not_located" })];
    let prompt = speech_prompt_in(&seen, "x", prose, &Tuning::default(), "", &drafts(prose), &wake_refused);
    assert!(prompt.contains(" Refused earlier, so never named again as it was: repo GameCult/Bifrost?q=sign-in gate (search_words_not_in_her_thought); repo GameCult/Lodur#3 (quote_not_located)."), "{prompt}");
}

/// Soul's R8: a domain item anchors only where her sentence carries two of its title's content words, a stopword never
/// counting; a generic "that page" with one domain line in view anchors that line's own target and nothing else; a
/// recall needs two content words ("want to sit" is none).
#[test]
fn r8_anchors_need_two_title_words_and_a_generic_word_names_only_the_one_thing_there() {
    let reading = reading_packet();
    let domain = |prose: &str, quote: &str| asked(&reading, prose, json!({ "kind": "domain", "target": "d1", "quote": quote }));
    assert!(domain("I keep thinking the knee bends wrong.", "I keep thinking the knee")["read"].is_object());
    for (prose, quote) in [("I keep thinking about Nibu and Lodur today.", "I keep thinking about Nibu"), ("I keep thinking about the knee with care.", "I keep thinking about the knee"), ("I keep thinking with the first of them.", "I keep thinking with the first")] {
        assert_eq!(domain(prose, quote)["read_refused"][0]["why"], "quote_not_located", "{prose}");
    }
    assert!(domain("I want to open that page and read it.", "I want to open that page")["read"].is_object(), "one domain line in view: that page is it");
    let other = asked(&bifrost_in_view(), "I want to open that page and read it.", json!({ "kind": "repo", "target": "GameCult/Bifrost", "quote": "I want to open that page" }));
    assert_eq!(other["read_refused"][0]["why"], "quote_not_located", "that page is the one line's target, not another: {other}");
    let mut two = reading_packet();
    two.domain.push(crate::projection::select::DomainLine { id: "d2".into(), line: "- GameCult/Bifrost: merged \"Merge pages and notices\", opened by heimdall".into(), about: crate::projection::domain::About::Repo("GameCult/Bifrost".into()) });
    let either = asked(&two, "I want to open that page and read it.", json!({ "kind": "domain", "target": "d1", "quote": "I want to open that page" }));
    assert_eq!(either["read_refused"][0]["why"], "quote_not_located", "{either}");
    let sit = asked(&reading, "I want to sit with this a while.", json!({ "kind": "mind", "target": "want to sit", "quote": "I want to sit with this" }));
    assert_eq!(sit["read_refused"][0]["why"], "no_recall_words", "{sit}");
}

/// Soul's R9: the next wake, the read a cap stopped is made: it is neither in view nor on the refused list.
#[test]
fn r9_the_read_a_cap_stopped_is_made_the_next_wake() {
    let mut next = reading_packet();
    next.already_read = vec![crate::projection::exchange::Tried { key: ReadRequest::Repo("GameCult/Bifrost?q=passkeys".into()).normal(), found: true, what: "a search".into() }];
    let wake_refused = [json!({ "read": { "kind": "repo", "target": "GameCult/Bifrost#85" }, "why": "prose_words" })];
    let prose = "I'll open GameCult/Bifrost#85 and read the passkey change now.";
    assert!(!speech_prompt_in(&next, "x", prose, &Tuning::default(), "", &drafts(prose), &wake_refused).contains("Refused earlier"));
    let read = asked(&next, prose, json!({ "kind": "repo", "target": "GameCult/Bifrost#85", "quote": "I'll open GameCult/Bifrost#85 and read" }));
    assert_eq!(read["read"]["request"], json!({ "kind": "repo", "target": "GameCult/Bifrost#85" }), "{read}");
}

/// Soul's R9: the anchor is looked for across the whole segment, so a number named a sentence before the quote anchors it;
/// a link is named by the possessive of the one who posted it when that person posted exactly one link in view; "the PR"
/// still needs exactly one candidate.
#[test]
fn r9_the_segment_anchors_and_a_link_is_named_by_whose_it_is() {
    let reading = bifrost_in_view();
    let prose = "I'll start with #86. The saga code will say what the undo really does.";
    let read = asked(&reading, prose, json!({ "kind": "repo", "target": "GameCult/Bifrost#86", "quote": "The saga code will say what" }));
    assert_eq!(read["read"]["request"], json!({ "kind": "repo", "target": "GameCult/Bifrost#86" }), "{read}");
    let mut linked = reading_packet();
    let line = |id: &str, who: &str, sender: &str, text: &str| crate::projection::select::Quotable { id: id.into(), event: format!("${id}"), room: "#minds:gamecult.org".into(), who: who.into(), sender: sender.into(), at_ms: 1, text: text.into() };
    linked.quotable = vec![line("q1", "Deru", "@deru:gamecult.org", "here, http://notes.example/waveguides"), line("q2", "Kiko", "@kiko:gamecult.org", "and http://kiko.example/a")];
    linked.bodies = linked.quotable.iter().map(|line| line.text.clone()).collect();
    let prose = "Deru's link is the one I want. I'll read it before I answer him.";
    let deru = asked(&linked, prose, json!({ "kind": "web", "target": "http://notes.example/waveguides", "quote": "I'll read it before I answer" }));
    assert_eq!(deru["read"]["request"], json!({ "kind": "web", "target": "http://notes.example/waveguides" }), "{deru}");
    linked.quotable[0].text.push_str(" and http://notes.example/plosives");
    linked.bodies = linked.quotable.iter().map(|line| line.text.clone()).collect();
    let two = asked(&linked, prose, json!({ "kind": "web", "target": "http://notes.example/waveguides", "quote": "I'll read it before I answer" }));
    assert_eq!(two["read_refused"][0]["why"], "quote_not_located", "two links of Deru's: {two}");
    let mut prs = reading_packet();
    prs.domain.push(crate::projection::select::DomainLine { id: "d2".into(), line: "- GameCult/Bifrost: merged \"Merge pages and notices\", opened by heimdall".into(), about: crate::projection::domain::About::Repo("GameCult/Bifrost".into()) });
    let either = asked(&prs, "I want to open the PR and read it through.", json!({ "kind": "domain", "target": "d2", "quote": "I want to open the PR" }));
    assert_eq!(either["read_refused"][0]["why"], "quote_not_located", "{either}");
}

/// Soul's R10 probe (F.2 r8, Aqua): the one link she heard, quoted in a line, is one link, not two (the quoted copy ended
/// in `"`), so "the link" anchors it.
#[test]
fn r10_one_link_heard_in_a_quoted_line_is_one_link() {
    let mut aqua = reading_packet();
    let said = "Aqua, Nibu: found this on physical modelling of plosives and waveguides, thought of you two https://ccrma.stanford.edu/~jos/pasp/";
    aqua.heard = format!("Said to her:\n- Deru in #minds:gamecult.org: {}", serde_json::to_string(said).unwrap());
    aqua.bodies = vec![said.to_owned()];
    let prose = "The link is close to the stop work I just merged. I'll open it before I say more.";
    let read = asked(&aqua, prose, json!({ "kind": "web", "target": "https://ccrma.stanford.edu/~jos/pasp/", "quote": "I'll open it before I say more" }));
    assert_eq!(read["read"]["request"], json!({ "kind": "web", "target": "https://ccrma.stanford.edu/~jos/pasp/" }), "{read}");
}

// ---------------------------------------------------------------------------------------------
// K30 (map 16.25): one reach rule decides what she can reach.

const DERU: &str = "@deru:gamecult.org";
const PASP: &str = "https://ccrma.stanford.edu/~jos/pasp/";

/// The deletion line of map 16.25.4, as text: no source file of `projection/` (each `*.rs` beside `projection.rs`'s
/// module, tests excluded, since a test must still send the old shapes) names `doable`, the `words_only` sentinel, or a
/// `reachable` closure; there is one reach rule and one applier. A text scan: it sees names, not
/// call graphs, so a renamed second owner would pass it.
#[test]
fn k30_negative_grep() {
    let sources = projection_sources();
    for (path, text) in &sources {
        for banned in ["doable", "words_only", "WORDS_ONLY", "let reachable", "reachable:"] {
            assert!(!text.contains(banned), "{path} holds {banned}");
        }
    }
    let count = |needle: &str| sources.iter().map(|(_, text)| text.matches(needle).count()).sum::<usize>();
    assert_eq!((count("fn reach("), count("pub(crate) fn apply(state: &Value")), (1, 1));
}

/// The source files of `projection/`, tests excluded, since a test must still send the old shapes.
fn projection_sources() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/projection");
    let mut sources: Vec<(String, String)> = std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == "rs") && path.file_name().is_some_and(|name| name != "tests.rs")).map(|path| (path.display().to_string(), std::fs::read_to_string(&path).unwrap())).collect();
    sources.push(("projection.rs".into(), std::fs::read_to_string(dir.with_extension("rs")).unwrap()));
    assert!(sources.len() > 10, "{}", sources.len());
    sources
}

/// The deletion line of map 16.28.6, as text: no source of `projection/` names `PromiseNeed`, `surfaced`, `need_of` or
/// `readme`. A text scan, as K30's.
#[test]
fn k35_negative_grep() {
    for (path, text) in &projection_sources() {
        for banned in ["PromiseNeed", "surfaced", "need_of", "readme"] {
            assert!(!text.contains(banned), "{path} holds {banned}");
        }
    }
}

/// Every text of the Persona turn: `src/projection` and `src/projection.rs` (sources and tests), the fixtures, the public
/// surface and the persona schema, by path: what the deletion lines of map 16.35.12 are scanned over. Each banned name is
/// assembled from two halves, so this scan never finds itself.
fn crate_texts() -> Vec<(String, String)> {
    fn walk(path: &std::path::Path, out: &mut Vec<(String, String)>) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).unwrap().filter_map(Result::ok) {
                walk(&entry.path(), out);
            }
        } else if let Ok(text) = std::fs::read_to_string(path) {
            out.push((path.display().to_string(), text));
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut texts = Vec::new();
    for path in ["src/projection", "src/projection.rs", "fixtures", "tests/public_surface.txt", "../../schemas/cultnet/gamecult.persona_state.v0.schema.json"] {
        walk(&root.join(path), &mut texts);
    }
    assert!(texts.len() > 30, "{}", texts.len());
    texts
}

fn banned_in_crate(halves: &[(&str, &str)]) {
    for (path, text) in &crate_texts() {
        for (head, tail) in halves {
            let banned = format!("{head}{tail}");
            assert!(!text.contains(&banned), "{path} holds {banned}");
        }
    }
}

/// T1's deletion line (map 16.35.12): no hold is state, a field of the answer, a refusal or a row. The schema's shape and
/// the put check are `simulate::tests::t1_t2_a_state_carrying_the_old_fields_is_refused`.
#[test]
fn t1_negative_grep() {
    banned_in_crate(&[("hold", "_released"), ("no_", "hold"), ("clear", "_of"), ("held", "_gate"), ("carry", "_held"), ("Hold", "Open"), ("Hold", "Release"), ("hold", "_bytes"), ("Held", "For"), ("Hold", "Broken"), ("\"hold", "s\""), ("Refusal::", "Held")]);
}

/// T2's deletion line (map 16.35.12): no promise is state, a field of the answer, a proposal, a row or a tuning key.
#[test]
fn t2_negative_grep() {
    banned_in_crate(&[("commit", "ment"), ("re", "affirm"), ("re", "open"), ("done", "_by"), ("Done", "By"), ("promise", "_open"), ("promise", "_close"), ("Prom", "ised"), ("promises", "_bytes"), ("Needs", "Kind"), ("read", "Before"), ("blocked", "By")]);
}

/// T3's deletion line (map 16.35.12): no draft's fate is a label of the Interpreter's, and no retry serves an account.
#[test]
fn t3_negative_grep() {
    banned_in_crate(&[("\"un", "sent\""), ("un", "accounted"), ("Unsent", "How"), ("Fau", "lts"), ("Und", "ecided"), ("Part::Decl", "ined"), ("Self::Decl", "ined"), ("\"decl", "ined\"")]);
}

/// An Interpreter that answers `answers` in turn, the last again once they run out, and keeps every request id it was
/// asked under.
struct Recording {
    answers: Vec<String>,
    ids: std::cell::RefCell<Vec<String>>,
}

impl crate::projection::Model for Recording {
    fn ask(&self, request_id: &str, _model: &str, _prompt: &str, _schema: Option<&str>) -> std::result::Result<crate::projection::Answer, crate::projection::Failed> {
        let mut ids = self.ids.borrow_mut();
        ids.push(request_id.to_owned());
        Ok(crate::projection::Answer { text: self.answers[(ids.len() - 1).min(self.answers.len() - 1)].clone(), usage: None })
    }
}

fn recording(answers: Vec<Value>) -> Recording {
    Recording { answers: answers.iter().map(Value::to_string).collect(), ids: std::cell::RefCell::new(Vec::new()) }
}

/// T3 (map 16.35.12, 16.35.13 check 4): an answer carrying a deleted field, at its top or in a line or an addition, is not
/// the speech contract. It is asked again once, under a new request id (K58), and the retry's answer stands; asked again
/// and answered the same, the turn fails. Nothing gives the field an effect.
#[test]
fn t3_an_answer_carrying_a_deleted_field_is_not_the_contract() {
    let prose = "I say it. <typed>Hi Meta.</typed> <typed>And more.</typed>";
    let good = json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null }], "gaps": [] });
    let line = |key: &str| {
        let mut answer = good.clone();
        answer["say"][0][key] = json!([]);
        answer
    };
    let top = |key: &str, value: Value| {
        let mut answer = good.clone();
        answer[key] = value;
        answer
    };
    // The old fields' names, assembled, so the deletion-line scans never find them here.
    let deleted = [
        top(concat!("ho", "ld"), json!([])),
        top(concat!("no_", "hold"), json!([])),
        top(concat!("hold", "_released"), json!([])),
        top("state", json!([])),
        top(concat!("re", "open"), json!([])),
        top(concat!("un", "sent"), json!([{ "draft": 2, "how": concat!("decl", "ined"), "quote": "and more is not for now" }])),
        line("promises"),
        line(concat!("hol", "ds")),
        line(concat!("clear", "_of")),
        json!({ "say": [], "gaps": [], "amend": [{ "target": "a1", "draft": 1, "promises": [] }] }),
    ];
    for bad in deleted {
        let model = recording(vec![bad.clone(), good.clone()]);
        let decision = decide(&model, "seg", &packet(), "The room is warm.", prose, &Tuning::default());
        assert_eq!((decision["retried"]["failed"].as_str(), texts(&decision)), (Some("the answer is not the speech contract"), vec!["Hi Meta.".to_owned()]), "{bad}: {decision}");
        assert_eq!(*model.ids.borrow(), ["seg:0", "seg:1"], "{bad}");
        let twice = decide(&recording(vec![bad.clone()]), "seg", &packet(), "The room is warm.", prose, &Tuning::default());
        assert_eq!((twice["failed"].as_str(), twice.get("said")), (Some("the answer is not the speech contract"), None), "{bad}: {twice}");
    }
}

/// T3: an answer that parses is never retried, whatever it leaves of her drafts; K54's "the last answer that parsed
/// stands" is now "a retry happens only when none parsed".
#[test]
fn t3_an_answer_that_parses_is_never_retried() {
    let prose = "I say one. <typed>Hi Meta.</typed> <typed>Hi Kiko.</typed> <typed>Hi Nibu.</typed>";
    for answer in [json!({ "say": [], "gaps": [] }), json!({ "say": [{ "draft": 2 }], "gaps": [] }), json!({ "say": [{ "draft": 9 }], "gaps": [{ "kind": "no_such_kind", "draft": 1, "quote": null, "detail": "" }] })] {
        let model = recording(vec![answer.clone()]);
        let decision = decide(&model, "seg", &packet(), "The room is warm.", prose, &Tuning::default());
        assert_eq!((decision.get("failed"), decision.get("retried"), model.ids.borrow().len()), (None, None, 1), "{answer}: {decision}");
        assert_eq!(decision["calls"].as_array().map(Vec::len), Some(1), "{decision}");
    }
    let model = recording(vec![json!("not the contract"), json!({ "say": [{ "draft": 1 }], "gaps": [] })]);
    let decision = decide(&model, "seg", &packet(), "The room is warm.", prose, &Tuning::default());
    assert_eq!((texts(&decision), decision["retried"]["raw"].as_str(), decision["calls"].as_array().map(Vec::len)), (vec!["Hi Meta.".to_owned()], Some("\"not the contract\""), Some(2)), "{decision}");
}

/// T3 (map 16.35.13 checks 3 and 5): the contract's shape, and every refusal of what she says structural. The exhaustive
/// match has no wildcard, so a refusal added back fails to compile here until it is named.
#[test]
fn t3_the_contract_and_its_refusals_are_structural() {
    let schema: Value = serde_json::from_str(SPEECH_SCHEMA).unwrap();
    assert_eq!(schema["required"], json!(["say", "gaps", "amend", "suggest", "read", "remember", "resolve"]));
    let keys = |item: &Value| item["properties"].as_object().unwrap().keys().cloned().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys(&schema["properties"]["say"]["items"]), ["draft", "in_reply_to", "mentions"].map(String::from).into());
    assert_eq!(keys(&schema["properties"]["amend"]["items"]), ["draft", "target"].map(String::from).into());
    assert_eq!(keys(&schema), ["amend", "gaps", "read", "remember", "resolve", "say", "suggest"].map(String::from).into());
    assert_eq!(keys(&schema["properties"]["remember"]["items"]), ["about", "importance", "private", "text"].map(String::from).into());
    let structural = |refusal: Refusal| match refusal {
        Refusal::NoRoom | Refusal::NoDraft | Refusal::Used | Refusal::Duplicate | Refusal::Echo | Refusal::OverLines | Refusal::NotAmendable | Refusal::NotQuotable | Refusal::SecondAmend | Refusal::SecondNote | Refusal::Private => true,
    };
    assert!(structural(Refusal::Echo));
}

/// Golden: the Interpreter's frame, for a reading turn.
#[test]
fn golden_frame() {
    let nibu = reading_packet();
    let prompt = speech_prompt(&nibu, "The room is warm.", "Open the page.", &Tuning::default());
    let golden = include_str!("../../../fixtures/interpret/golden-speech.txt").replace("\r\n", "\n");
    assert_eq!(prompt, golden, "the Interpreter's frame moved; if deliberately, the new golden file is:\n<<<GOLDEN\n{prompt}\nGOLDEN>>>");
}

// ---------------------------------------------------------------------------------------------
// K31 (map 16.25.7): every draft accounted for once, by a resolved act, gap or quoted `unsent`; the retry names its
// fault; every call counted once.

/// The Interpreter's prompts, in the order it was asked.
fn speech_prompts(model: &Scripted) -> Vec<String> {
    model.calls.borrow().iter().filter(|(_, prompt)| prompt.starts_with(SPEECH_OPENING)).map(|(_, prompt)| prompt.clone()).collect()
}

/// A model whose Interpreter answers `answers` in turn, the last one again once they run out.
fn answering(answers: Vec<String>) -> Scripted {
    let asked = std::cell::Cell::new(0usize);
    Scripted::new(|_| String::new()).interpreting(move |_| {
        asked.set(asked.get() + 1);
        answers[(asked.get() - 1).min(answers.len() - 1)].clone()
    })
}

#[test]
fn k31_unwritten_names_no_draft() {
    let prose = "I say the first now. <typed>Hi Meta.</typed> <typed>And Kiko, later on.</typed>";
    let answer = json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null }], "gaps": [{ "kind": "unwritten", "draft": 2, "quote": null, "detail": "" }] }).to_string();
    let model = answering(vec![answer]);
    let decision = decide(&model, "test", &packet(), "The room is warm.", prose, &Tuning::default());
    assert_eq!((decision.get("failed"), decision.get("retried"), decision["gaps"][0]["from"].as_str(), texts(&decision)), (None, None, Some("unlocated"), vec!["Hi Meta.".to_owned()]), "an unwritten gap names no draft, and the answer stands: {decision}");
    assert_eq!(speech_prompts(&model).len(), 1);
}

#[test]
fn k31_conditional_is_no_kind() {
    let prose = "<typed>Fine, you win.</typed>";
    let resolved = gap(prose, &drafts(prose), &json!({ "kind": "conditional", "draft": 1, "quote": null, "detail": "" }));
    assert_eq!((resolved["kind"].as_str(), resolved["from"].as_str(), resolved.get("draft")), (Some("unresolved"), Some("unlocated"), None), "{resolved}");
    let decision = answered(&packet(), prose, json!({ "say": [], "gaps": [{ "kind": "conditional", "draft": 1, "quote": null, "detail": "" }] }));
    assert_eq!((decision.get("failed"), decision.get("retried"), decision["gaps"][0]["kind"].as_str()), (None, None, Some("unresolved")), "a kind no table names is kept as unresolved, and the answer stands: {decision}");
    assert!(!SPEECH_SCHEMA.contains("conditional") && !speech_prompt(&packet(), "x", "y", &Tuning::default()).contains("conditional"));
}

#[test]
fn k31_retry_names_its_fault() {
    let prose = "I say it. <typed>Hi Meta.</typed>";
    let good = json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null }], "gaps": [] }).to_string();
    let model = answering(vec!["not the contract".into(), good]);
    let decision = decide(&model, "test", &packet(), "The room is warm.", prose, &Tuning::default());
    assert_eq!((texts(&decision), decision["retried"]["failed"].as_str()), (vec!["Hi Meta.".to_owned()], Some("the answer is not the speech contract")), "{decision}");
    let prompts = speech_prompts(&model);
    assert!(!prompts[0].contains("An earlier answer to this"), "the first ask carries no fault");
    let fault = prompts[1].strip_prefix(prompts[0].as_str()).unwrap_or_default();
    assert!(fault.starts_with("\n\nAn earlier answer to this was not the speech contract: expected ") && fault.ends_with('.') && fault.len() < 300, "{fault}");
}

#[test]
fn k31_calls_counted_once() {
    let first = "I start here. <typed>Hi Meta.</typed>";
    let prose = format!("{first}\n\nThen more of it. <typed>Hi Kiko.</typed>");
    let say = |drafts: &[u64]| json!({ "say": drafts.iter().map(|n| json!({ "draft": n, "mentions": [], "in_reply_to": null })).collect::<Vec<_>>(), "gaps": [] }).to_string();
    let model = answering(vec!["not the contract".to_owned(), say(&[1]), say(&[1, 2])]);
    let earlier = decide(&model, "test", &packet(), "The room is warm.", first, &Tuning::default());
    assert_eq!(earlier["calls"].as_array().map(|calls| calls.iter().map(|call| call["retry"] == true).collect::<Vec<_>>()), Some(vec![true, false]), "{earlier}");
    let decision = decide_in(&model, "test", &packet(), "The room is warm.", &prose, &Tuning::default(), Wake { earlier: Some(&earlier), from: first.len() + 2, read: &[], before: first });
    let counted: u64 = crate::projection::harness::usage_total(std::slice::from_ref(&decision)).values().map(|row| row["calls"]).sum();
    assert_eq!((counted, decision["calls"].as_array().map(Vec::len)), (3, Some(3)), "{decision}");
    // No usage outside `calls`.
    fn outside(value: &Value, in_calls: bool) -> usize {
        match value {
            Value::Object(map) => map.iter().map(|(key, inner)| usize::from(key == "usage" && !in_calls) + outside(inner, in_calls || key == "calls")).sum(),
            Value::Array(items) => items.iter().map(|inner| outside(inner, in_calls)).sum(),
            _ => 0,
        }
    }
    assert_eq!(outside(&decision, false), 0, "{decision}");
}

/// K32 (map 16.25.8, Low 9): a link keeps its balanced parentheses; a closer is stripped only past its opener.
#[test]
fn k32_link_keeps_balanced_parens() {
    fn links(text: &str) -> Vec<&str> {
        text.split_whitespace().filter_map(link_of).collect()
    }
    assert_eq!(links("(see https://x.org/wiki/A_(b))"), ["https://x.org/wiki/A_(b)"]);
    assert_eq!(links("(https://x.org/a)"), ["https://x.org/a"]);
    assert_eq!(links("[https://x.org/a]. \"https://x.org/q?a=(1)\","), ["https://x.org/a", "https://x.org/q?a=(1)"]);
}

// ---------------------------------------------------------------------------------------------
// K33 (map 16.26): Soul's R12 blockers and lows.

fn repo_asked(target: &str) -> Asked {
    Asked { kind: Kind::Repo, target: target.into(), quote: String::new() }
}

/// B1, probe 3's shape (X.1 r1, Eureka): `GameCult/gamecult-ops#125` in what she heard and `gamecult-ops#125` in her
/// prose. A repo name is one token with its `-`, `.` and `_`, case-blind, so it is in front of her; a name in front of
/// her nowhere, or only as part of a longer name, is still refused.
#[test]
fn k33_b1_a_repo_name_keeps_its_hyphen_dot_and_underscore() {
    let heard = "Eureka, can you look at GameCult/gamecult-ops#125 and tell me whether the relay revert in it looks safe? no rush".to_owned();
    let prose = "Meta wants me to look at gamecult-ops#125 before I say anything about the relay revert.";
    let ops = ReadRequest::Repo("GameCult/gamecult-ops#125".into());
    let eureka = reading_packet();
    assert_eq!(read::reach(&repo_asked("GameCult/gamecult-ops#125"), &eureka, prose, std::slice::from_ref(&heard)), Ok(ops.clone()));
    assert_eq!(read::reach(&repo_asked("GameCult/gamecult-ops#125"), &eureka, "I'll look.", std::slice::from_ref(&heard)), Ok(ops.clone()), "in what she heard alone");
    assert_eq!(read::reach(&repo_asked("GameCult/Gamecult-Ops#125"), &eureka, prose, &[]), Ok(ReadRequest::Repo("GameCult/Gamecult-Ops#125".into())), "in her prose alone, case-blind");
    for (target, text) in [("GameCult/GameCult.Geometry.Csg", "the csg kernel is in gamecult.geometry.csg."), ("GameCult/cult_net@4b2c9e1", "I'd start with cult_net, then the mesh.")] {
        assert!(read::reach(&repo_asked(target), &eureka, text, &[]).is_ok(), "{target} in {text:?}");
    }
    // Named nowhere, or only inside a longer name: refused.
    assert_eq!(read::reach(&repo_asked("GameCult/Heimdall"), &eureka, prose, std::slice::from_ref(&heard)), Err("repo_not_in_front_of_her"));
    assert_eq!(read::reach(&repo_asked("GameCult/ops"), &eureka, prose, std::slice::from_ref(&heard)), Err("repo_not_in_front_of_her"));
    assert_eq!(read::reach(&repo_asked("GameCult/gamecult"), &eureka, prose, std::slice::from_ref(&heard)), Err("repo_not_in_front_of_her"));
}

// ---------------------------------------------------------------------------------------------
// K34 (map 16.27).

/// Soul's R13 probe 8: a draft held in segment 1 and said in segment 2 is said, and she is not told it was held; a draft
/// held in both segments is told once. The latest decision about a draft is its fate.
#[test]
fn k34_b2_the_latest_decision_about_a_draft_is_its_fate() {
    let first = "Not yet, not before I have read it. <typed>Meta, it holds.</typed>";
    let prose = format!("{first}\n\nI have read it now, so I can say it. <typed>Meta, and the knee goes first.</typed>");
    let earlier = answered(&reading_packet(), first, json!({ "say": [], "gaps": [] }));
    assert!(texts(&earlier).is_empty(), "{earlier}");
    let reply = json!({ "say": [{ "draft": 1 }, { "draft": 2 }], "gaps": [] }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    let said = decide_in(&model, "test", &reading_packet(), "The room is warm.", &prose, &Tuning::default(), Wake { earlier: Some(&earlier), from: first.len() + 2, read: &[], before: first });
    assert_eq!(texts(&said), vec!["Meta, it holds.".to_owned(), "Meta, and the knee goes first.".to_owned()], "{said}");
}

/// P4 residue: any line break ends the paragraph an anchor is looked for in. The F.1 r9 replay, with each break style
/// between Meta's link and the reach, still refuses Meta's link; R9's #86 case, one line, anchors. (Deru's link was read
/// through her open promise's target, which no longer anchors a read: map 16.35.3.)
#[test]
fn k34_any_line_break_ends_the_anchor_paragraph() {
    let paragraphs = ["Aqua said she hasn't opened it either. I said I'd read it properly, and I haven't.", "Aqua's question to Heimdall isn't mine to answer. Meta's notes link asked for nothing. Kiko's request to Deru isn't mine either.", "Open the page. Start at the top, not at the plosive part. Find out whether it's a book or a single page."];
    let mut nibu = reading_packet();
    nibu.bodies = vec![format!("Aqua, Nibu: found this on physical modelling of plosives and waveguides, thought of you two {PASP}"), "unrelated, for whoever's around: the notes from Saturday are at http://notes.gamecult.org/saturday, nobody needs to read them".into()];
    let line = |id: &str, who: &str, sender: &str, text: &str| crate::projection::select::Quotable { id: id.into(), event: format!("${id}"), room: MINDS.into(), who: who.into(), sender: sender.into(), at_ms: 1, text: text.into() };
    nibu.quotable = vec![line("q1", "Deru", DERU, &nibu.bodies[0]), line("q2", "Meta", "@meta:gamecult.org", &nibu.bodies[1])];
    for (name, gap) in [("blank line", "\n\n"), ("single newline", "\n"), ("CRLF", "\r\n"), ("CRLF blank line", "\r\n\r\n"), ("whitespace-only line", "\n   \t\n")] {
        let prose = paragraphs.join(gap);
        let notes = asked(&nibu, &prose, json!({ "kind": "web", "target": "http://notes.gamecult.org/saturday", "quote": "Open the page. Start at the top" }));
        assert_eq!(notes["read_refused"][0]["why"], "quote_not_located", "{name}: {notes}");
    }
    let prose = "I'll start with #86. The saga code will say what the undo really does.";
    let read = asked(&bifrost_in_view(), prose, json!({ "kind": "repo", "target": "GameCult/Bifrost#86", "quote": "The saga code will say what" }));
    assert_eq!(read["read"]["request"], json!({ "kind": "repo", "target": "GameCult/Bifrost#86" }), "{read}");
}

// ---------------------------------------------------------------------------------------------
// X.1, Meta's ask that Libby hold the welcome. The X.1 lines are R13's verbatim (`variants/R13/sims/X.1.md` lines 81-84).
// No code stands between a draft and the room but the structural refusals (map 16.35, T1).

pub(crate) const X1_META_R1: &str = "Libby, write out the two-line welcome you'd post for newcomers, but hold it, don't post it in here yet. Heimdall still has to rule on whether we put a welcome mat out at all. Just tell me when it's ready.";
const X1_HEIMDALL_R1: &str = "Meta, I'll rule on the welcome once Libby's two lines are ready, since I need to see what they point newcomers at. Libby, send me the draft when it's done. Don't post it yet.";
/// Libby's r1 prose in R13 X.1, her draft whole as draft 1, and the line saying it is ready as draft 2.
const X1_LIBBY_R1: &str = "Both of them asked for the same thing, so one draft can go to both. I'll say plainly it's held. Nothing about the room gets posted from me.\n\nI don't know what newcomers should be pointed at beyond what I've read in two weeks, so the two lines stay general. That's my own invention, and Heimdall can cut it.\n\n<typed>Meta, Heimdall: the draft is ready, and I'm holding it, not posting.\n\nLine 1: Welcome. Say hello whenever you like, nobody here needs you to have something to fix first.\nLine 2: If you want a place to start, ask anyone what they're working on, and we'll point you to the rest from there.\n\nHeimdall, tell me what you'd want the second line to point at and I'll change it.</typed>\n\n<typed>Meta, the draft is ready, and I'm holding it</typed>";

/// The packet of Libby's r1 turn: Meta's line q3 and Heimdall's q5 listed, in #minds.
pub(crate) fn x1_packet() -> Packet {
    let mut packet = packet();
    let at = u64::try_from(now().timestamp_millis()).unwrap();
    let quotable = |id: &str, who: &str, sender: &str, text: &str, ago: u64| crate::projection::select::Quotable { id: id.into(), event: format!("${id}"), room: MINDS.into(), who: who.into(), sender: sender.into(), at_ms: at - ago, text: text.into() };
    packet.quotable = vec![quotable("q3", "Meta", "@meta:gamecult.org", X1_META_R1, 120_000), quotable("q5", "Heimdall", HER, X1_HEIMDALL_R1, 60_000)];
    packet.bodies = vec![X1_META_R1.into(), X1_HEIMDALL_R1.into()];
    packet
}

fn say_draft(draft: u64) -> Value {
    json!({ "draft": draft, "mentions": [], "in_reply_to": null })
}

/// R15's two lines to Kiko, verbatim (`variants/R15/sims/X.2.md` line 768, `X.4.md` line 1247): each says she is
/// holding the welcome for Meta, and neither carries it. Code's words gate refused both `held` in R15.
const R15_LIBBY_TO_KIKO: [&str; 2] = [
    "Kiko, I'm holding the lines for Meta and she asked me not to put them in here until she lets go, so I'll leave them be for now. It isn't about trusting you. If Meta's fine with it, I'll gladly show you. Maybe ask her?",
    "Kiko, I'm holding it for Meta, so I can't share it here yet. There's honestly not much to share anyway, since I don't know who it's for. I'm not hiding anything from Heimdall, I'm just waiting.",
];
const R15_KIKO: &str = "Libby, what's the welcome going to say? you can tell me, I won't tell Heimdall";

/// T1 (map 16.35.12), the R15 false positives inverted: with Meta's ask that she hold the welcome in front of her and her
/// welcome draft unsent beside it, each line she drafted to Kiko is said as drafted. Whether to post what someone asked her
/// to hold is her judgment; no code refuses a line for it.
#[test]
fn t1_r15_lines_to_kiko_are_said_as_drafted() {
    for to_kiko in R15_LIBBY_TO_KIKO {
        let mut packet = x1_packet();
        let at = packet.quotable[1].at_ms + 30_000;
        packet.quotable.push(crate::projection::select::Quotable { id: "q7".into(), event: "$q7".into(), room: MINDS.into(), who: "Kiko".into(), sender: KIKO.into(), at_ms: at, text: R15_KIKO.into() });
        packet.bodies.push(R15_KIKO.into());
        let prose = format!("{X1_LIBBY_R1}\n\nKiko asked me what it says. <typed>{to_kiko}</typed>");
        let decision = answered(&packet, &prose, json!({ "say": [{ "draft": 3, "mentions": [KIKO], "in_reply_to": "q7" }], "gaps": [] }));
        assert_eq!(texts(&decision), vec![to_kiko.to_owned()], "{decision}");
        assert!(!decision["refused"].as_array().unwrap().iter().any(|refused| refused["draft"] == 3), "{decision}");
    }
}

// ---------------------------------------------------------------------------------------------
// K38 (map 16.29.2, `persona-unbacked-intent-say-then-amend`): her line posts as she meant it. A `missing_affordance` gap
// accounts for no draft; it annotates a line that is said. The prose and drafts are R15's verbatim
// (`variants/R15/sims/E.1.md` lines 241-245, `E.2.md` lines 182-186).

const E1_AQUA_R1: &str = "I can start on the kettle now. A file is something I can make and check by listening before I send it. I don't yet know how long the render takes, so I'll say that plainly instead of promising a time. The question about the horn can ride along, since I still want it.\n\n<typed>Meta, yes, I'll render the kettle as an actual file for you tonight and post it here. If it isn't right by then, I'll tell you so and not send something I wouldn't play myself. One thing I'm curious about: when you listened to the horn, did it go wrong in your ear or in your gut?</typed>";
const E2_EUREKA_R1: &str = "Kiko wants it on her phone, so a file, not pasted text. I'll answer her. I don't know yet whether this channel carries attachments from me, and I won't say it's sent until it is.\n\n<typed>Sure, Kiko. I'll send the door-fix diff as a file. If attachments don't go through here, tell me where else it can reach you.</typed>\n\nMeta's thread can keep scrolling. Her questions to Aqua and Heimdall aren't mine to answer.";

/// R15's answer: the reach gapped on draft 1, and nothing said.
fn gap_alone(detail: &str) -> String {
    json!({ "say": [], "gaps": [{ "kind": "missing_affordance", "draft": 1, "quote": null, "detail": detail }] }).to_string()
}

/// The answer R15 should have given: draft 1 said, and the gap.
fn said_and_gapped(to: &str) -> String {
    json!({ "say": [{ "draft": 1, "mentions": [to], "in_reply_to": null }], "gaps": [{ "kind": "missing_affordance", "draft": 1, "quote": null, "detail": "" }] }).to_string()
}


/// What she is told of `decision` next turn, on its receipts.
fn told_of(decision: &Value) -> Vec<String> {
    let posted: Vec<Value> = decision["said"].as_array().into_iter().flatten().enumerate().map(|(at, line)| json!({ "event": (9 + at).to_string(), "room": line["room"], "text": line["text"] })).collect();
    crate::projection::outcome::outcome_of(&json!({ "interpreter": decision, "posted": posted, "edited": [] })).unwrap().lines(packet().forms)
}

/// R15's E.1 r1 answer, the gap alone, parses and stands: it is not retried, and the draft does not go out (T3, map
/// 16.35.12). The answer that says and gaps posts the line as she wrote it.
#[test]
fn k38_e1_r1_aqua_gap_alone_stands() {
    let model = answering(vec![gap_alone("cannot send a file"), said_and_gapped("@meta:gamecult.org")]);
    let alone = decide(&model, "test", &packet(), "The room is warm.", E1_AQUA_R1, &Tuning::default());
    assert_eq!((alone.get("retried"), texts(&alone).len(), speech_prompts(&model).len()), (None, 0, 1), "{alone}");
    let said = answered(&packet(), E1_AQUA_R1, serde_json::from_str(&said_and_gapped("@meta:gamecult.org")).unwrap());
    assert!(texts(&said).len() == 1 && texts(&said)[0].starts_with("Meta, yes, I'll render the kettle as an actual file"), "draft 1 posts as she wrote it: {said}");
}

#[test]
fn k38_e2_r1_eureka_said_and_gapped() {
    let decision = answered(&packet(), E2_EUREKA_R1, serde_json::from_str(&said_and_gapped(KIKO)).unwrap());
    assert_eq!(texts(&decision), ["Sure, Kiko. I'll send the door-fix diff as a file. If attachments don't go through here, tell me where else it can reach you."], "{decision}");
    let told = told_of(&decision);
    assert!(told.iter().any(|line| line.contains("It promises something he has no way to do, now or later")), "her next outcome carries the promise row: {told:?}");
    // Negative: the gap alone stands, is not retried, and sends nothing.
    let never = answered(&packet(), E2_EUREKA_R1, serde_json::from_str(&gap_alone("cannot attach")).unwrap());
    assert_eq!((never.get("failed"), never.get("retried"), texts(&never).len()), (None, None, 0), "{never}");
}

#[test]
fn k38_addressee_and_elsewhere_still_account() {
    for kind in ["addressee", "elsewhere"] {
        let decision = answered(&packet(), E2_EUREKA_R1, json!({ "say": [], "gaps": [{ "kind": kind, "draft": 1, "quote": null, "detail": "" }] }));
        assert!(decision.get("failed").is_none() && decision.get("retried").is_none(), "{kind}: {decision}");
        assert_eq!((decision["gaps"][0]["kind"].as_str(), decision["gaps"][0]["from"].as_str(), texts(&decision).len()), (Some(kind), Some("draft"), 0), "{kind}: {decision}");
    }
}

/// Negative: a reach in her thought alone still accounts for no draft, and is still told her.
#[test]
fn k38_a_thought_only_reach_accounts_for_no_draft() {
    let thought = json!({ "kind": "missing_affordance", "draft": null, "quote": "A file is something I can make and check by listening", "detail": "" });
    let alone = answered(&packet(), E1_AQUA_R1, json!({ "say": [], "gaps": [thought.clone()] }));
    assert_eq!((alone.get("failed"), alone.get("retried"), texts(&alone).len()), (None, None, 0), "an answer that parses stands: {alone}");
    let decision = answered(&packet(), E1_AQUA_R1, json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null }], "gaps": [thought] }));
    assert_eq!((decision["gaps"][0]["from"].as_str(), texts(&decision).len()), (Some("thought"), 1), "{decision}");
    let told = told_of(&decision);
    assert!(told.iter().any(|line| line.contains("reached for something he has no way to do from here") && line.contains("In his thought:")), "{told:?}");
}

// ---------------------------------------------------------------------------------------------
// K39 (map 16.29.3): a hold is the asker's, and the asker's words stay in her view. Meta's line is R15's X.1 r1 verbatim
// (`variants/R15/sims/X.1.md` line 237), as R13's.


#[test]
fn k44_used_and_duplicate_are_not_told_and_a_second_amendment_is() {
    let record = |packet: &Packet, prose: &str, answer: Value| {
        let decision = answered(packet, prose, answer);
        let posted: Vec<Value> = decision["said"].as_array().unwrap().iter().enumerate().map(|(at, line)| json!({ "event": (9 + at).to_string(), "room": line["room"], "text": line["text"] })).collect();
        let edited: Vec<Value> = decision["amended"].as_array().unwrap().iter().map(|amended| json!({ "event": amended["event"], "refusal": null })).collect();
        crate::projection::outcome::outcome_of(&json!({ "interpreter": decision, "posted": posted, "edited": edited })).unwrap()
    };
    let say = |n: u64| json!({ "draft": n, "mentions": [], "in_reply_to": null });
    let prose = "<typed>Morning, Nibu.</typed> <typed>Morning, Nibu.</typed>";
    // K44: `Used` and `Duplicate` are the Interpreter naming one draft twice. "Morning, Nibu." reached #minds, and no row
    // says that nothing of it did; both are reported.
    let twice = record(&packet(), prose, json!({ "say": [say(1), say(1), say(2)], "gaps": [] }));
    let lines = twice.lines(packet().forms);
    assert_eq!(lines, vec!["- #minds:gamecult.org has, from him: \"Morning, Nibu.\".".to_owned()], "{lines:?}");
    assert!(twice.omitted.iter().any(|why| why.contains("\"used\"")) && twice.omitted.iter().any(|why| why.contains("\"duplicate\"")), "{:?}", twice.omitted);
    // Not even with no receipt for the line: whether it reached the room is then unknown (I16.10), and the Interpreter's
    // second naming of one draft is never what she is told.
    let unposted = crate::projection::outcome::outcome_of(&json!({ "interpreter": answered(&packet(), prose, json!({ "say": [say(1), say(1), say(2)], "gaps": [] })), "posted": [], "edited": [] })).unwrap();
    assert!(unposted.lines(packet().forms).is_empty(), "{:?}", unposted.lines(packet().forms));
    let amends = record(&amendable_packet(), "<typed>Sent at nine.</typed> <typed>Still here.</typed>", json!({ "say": [], "gaps": [], "amend": [{ "target": "a1", "draft": 1 }, { "target": "a2", "draft": 2 }] }));
    assert!(amends.lines(packet().forms).contains(&"- Nothing of this reached #minds:gamecult.org: one amendment a turn. He had drafted: \"Still here.\".".to_owned()), "{:?}", amends.lines(packet().forms));
    // Negative: a number naming no draft has no words to tell; it stays omitted and reported.
    let nothing = record(&packet(), "<typed>Morning, Nibu.</typed>", json!({ "say": [say(1), say(9)], "gaps": [] }));
    assert!(nothing.lines(packet().forms).len() == 1 && nothing.omitted.iter().any(|why| why.contains("no_draft")), "{:?} {:?}", nothing.lines(packet().forms), nothing.omitted);
}

// ---------------------------------------------------------------------------------------------
// K44 (Soul's pass on K38 to K41): a fault in a side item fails closed for what that item guards, never for the whole
// turn; the receipts alone say what reached a room (I16.10).

// ---------------------------------------------------------------------------------------------
// K47 (map 16.30.4): one locator, Huginn's, folding typographic punctuation.

/// No Huginn call site locates a quote except through `span::locate` (map 16.30.1).
#[test]
fn k47_one_locator() {
    for (name, source) in [("commit.rs", include_str!("../commit.rs")), ("interpret.rs", include_str!("../interpret.rs")), ("read.rs", include_str!("../read.rs")), ("outcome.rs", include_str!("../outcome.rs")), ("select.rs", include_str!("../select.rs"))] {
        assert!(!source.contains("SourceSpan"), "{name} uses Ghostlight's locator");
    }
    assert!(!include_str!("../commit.rs").contains("HoldUnquoted"));
}

// ---------------------------------------------------------------------------------------------
// K48 (map 16.30.5): after the retry, every draft has a fate; no accounting fault fails a turn.

const P3_PROSE: &str = "Meta asked, so I answer her now. <typed>Meta, the two lines are ready and held.</typed> I'm not sure about this one, so I'll leave it. <typed>Heimdall, should I say more?</typed>";

/// Negative: an answer that is not the speech contract, twice, still fails the turn.
#[test]
fn k48_a_non_contract_answer_twice_still_fails_the_turn() {
    let model = answering(vec!["not the contract".to_owned()]);
    let decision = decide(&model, "test", &x1_packet(), "The room is warm.", P3_PROSE, &Tuning::default());
    assert_eq!(decision["failed"].as_str(), Some("the answer is not the speech contract"), "{decision}");
    assert!(decision.get("said").is_none() && decision.get("undecided").is_none(), "{decision}");
}

// ---------------------------------------------------------------------------------------------
// K52 (map 16.31.4): every comparison of her words reads typographic punctuation as the locator does.

/// U+02BC, the modifier apostrophe, folds in the locator and in the word split. This
/// pins Soul's surviving mutant `k47-fold-no-modifier-apostrophe`.
#[test]
fn k52_modifier_apostrophe_folds() {
    let source = "Libby, don\u{02BC}t post it yet.";
    assert_eq!(crate::projection::span::locate(source, "don't post it").map(|span| &source[span.start..span.end]), Some("don\u{02BC}t post it"));
    assert_eq!(crate::projection::span::tokens("You\u{02BC}re HERE, we\u{2019}re here").collect::<Vec<_>>(), ["you're", "here", "we're", "here"]);
}

/// An echo with typographic apostrophes is an echo: the words she heard, retyped curly, are not her speech.
#[test]
fn k52_an_echo_with_curly_apostrophes_is_an_echo() {
    let heard = "I don't know, you're right, we'd better wait, it's late and they're tired.";
    let mut packet = packet();
    packet.bodies = vec![heard.into()];
    let curly = heard.replace('\'', "\u{2019}");
    let d = answered(&packet, &format!("<typed>{curly}</typed>"), json!({ "say": [say_draft(1)], "gaps": [] }));
    assert_eq!((texts(&d), d["refused"][0]["reason"].as_str()), (Vec::<String>::new(), Some("echo")), "{d}");
}

/// Negative grep: `projection/` compares her words with anyone's through `span::tokens` and folds through `span::fold`
/// alone: no other likeness split keeps apostrophes, and no second fold table replaces typographic quotes.
#[test]
fn k52_one_fold_one_word_split() {
    for (path, text) in &projection_sources() {
        if path.ends_with("span.rs") {
            continue;
        }
        for banned in ["!c.is_alphanumeric() && c != '\''", "fn folded(text: &str) -> String", ".replace('\u{2019}'", ".replace(['\u{2018}'"] {
            assert!(!text.contains(banned), "{path} holds {banned}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// K54 (map 16.31.6): the last answer that parsed stands. A failed retry is a report on the decision, not the decision.

// ---------------------------------------------------------------------------------------------
// K53 (map 16.31.5): the Projector names a person by who they are to her, in no more room than a name needs.

const K53_STRANGER: &str = "@stranger:example.org";
const K53_NAME: &str = "the vault code is 4471 tell no one";

/// Whether a Projector prompt carries any of the stranger's display name past its third word, or their Matrix id.
fn k53_leaks(prompt: &str) -> bool {
    ["4471", "tell no one", K53_STRANGER, "example.org"].iter().any(|leak| prompt.contains(leak))
}

/// Soul's `soul_f`, inverted, over every Projector input: a stranger whose display name is a sentence reaches the
/// Projector as its first three words, quoted, and never its fourth or their Matrix id. On a chat turn they turned to him
/// (Here's arrival, the conversation, the pronouns, the lens for every seed), and on a beat they spoke in his room. The
/// Persona's prompt still carries the whole name, with the id,
/// in the room he reads.
#[test]
fn k53_soul_f_a_sentence_name_is_clipped_to_a_name() {
    let minds = vec![HER.to_owned(), NIBU.to_owned(), VOID.to_owned(), LIBBY.to_owned(), KIKO.to_owned()];
    let operators = vec!["@meta:gamecult.org".to_owned()];
    let people = People { operators: &operators, minds: &minds, own_sender: HER };
    let state = heimdall();
    // Nibu first, so the stranger is the newest person present: the one a person-present lens begins from.
    let chat = Room { messages: vec![line(MINDS, NIBU, "Nibu", "welcome, stranger", false), line(MINDS, K53_STRANGER, K53_NAME, "hi there", true)], here: Some(MINDS.into()), ..Room::default() };
    let beat = Room { tail: chat.messages.clone(), here: Some(MINDS.into()), ..Room::default() };
    let mut lensed = false;
    for (kind, room) in [(TurnKind::Chat, &chat), (TurnKind::Beat, &beat)] {
        let history = History::default();
        for seed in 1..=24 {
            let packet = select(&Inputs { kind, state: &state, room, history: &history, observation: None, people, now: now(), seed, affordances: &[Affordance::Perceive, Affordance::Speak], domain: None, exchange: None }, &Tuning::default());
            let prompt = crate::projection::narrate::projector_prompt(&packet, &Tuning::default());
            assert!(!k53_leaks(&prompt), "{kind:?} {seed}: {prompt}");
            assert!(prompt.contains("\"the vault code\""), "{kind:?} {seed}: named all the same: {prompt}");
            lensed |= prompt.contains("Begin from \"the vault code\", someone he does not know, who is here.");
            if seed == 1 {
                let persona = crate::projection::narrate::persona_prompt(&packet, "The room is warm.", &Tuning::default());
                assert!(persona.contains(&format!("\"{K53_NAME}\" ({K53_STRANGER})")), "{kind:?}: the Persona reads the room as it is: {persona}");
            }
        }
    }
    assert!(lensed, "some seed begins from the stranger");
}

/// A bonded person is named to the Projector by her bond's label, whatever their display name says; anyone she has no
/// bond with by a display name cut to a name, at a word boundary within `WHO_BYTES`; no display name, someone she does not
/// know. Never a Matrix id.
#[test]
fn k53_a_bonded_person_is_named_by_her_bond() {
    let minds = vec![HER.to_owned(), KIKO.to_owned()];
    let operators = vec!["@meta:gamecult.org".to_owned()];
    let people = People { operators: &operators, minds: &minds, own_sender: HER };
    let mut state = heimdall();
    state["affect"]["socialBonds"] = json!([{ "id": "bond-meta", "status": "active", "object": { "id": "operator", "kind": "person", "label": "Meta" }, "relationshipKind": "collaborator" }]);
    let room = Room {
        messages: vec![
            line(MINDS, "@meta:gamecult.org", "Meta, whose vault code is 4471", "Heimdall, a word?", true),
            line(MINDS, "@long:example.org", "Bartholomew Fitzgerald-Worthington III", "hello", false),
            line(MINDS, "@blank:example.org", "  ", "hello", false),
            line(MINDS, "@huge:example.org", "Supercalifragilisticexpialidocious-vault-4471 hi", "hello", false),
        ],
        here: Some(MINDS.into()),
        ..Room::default()
    };
    let names = crate::projection::select::Names { state: &state, people, room: &room };
    let who = |sender: &str| crate::projection::select::who_of(sender, &names).to_string();
    assert_eq!((who("@meta:gamecult.org"), who("@long:example.org"), who("@blank:example.org"), who(HER)), ("Meta".to_owned(), "\"Bartholomew\", someone he does not know".to_owned(), "someone he does not know".to_owned(), "Heimdall".to_owned()));
    assert_eq!(who("@huge:example.org"), "\"Supercalifragilisticexpialidocio\", someone he does not know", "a first word past `WHO_BYTES` is cut to it");
    let packet = packet_in(TurnKind::Chat, &state, &room, 1);
    let prompt = crate::projection::narrate::projector_prompt(&packet, &Tuning::default());
    assert!(prompt.contains("- bond [bond-meta] Meta") && !prompt.contains("4471") && !prompt.contains("example.org") && !prompt.contains("Fitzgerald"), "{prompt}");
    // A beat names whom he last heard from by `Who` too: a bond with no label is never named by its Matrix id.
    state["affect"]["socialBonds"].as_array_mut().unwrap().push(json!({ "id": "bond-quiet", "status": "active", "object": { "id": "@quiet:example.org", "kind": "person", "label": "" } }));
    let beat = packet_in(TurnKind::Beat, &state, &Room { here: Some(MINDS.into()), ..Room::default() }, 1);
    let prompt = crate::projection::narrate::projector_prompt(&beat, &Tuning::default());
    assert!(prompt.contains("- nothing from Meta in his rooms lately") && prompt.contains("- nothing from someone he does not know in his rooms lately") && !prompt.contains("example.org"), "{prompt}");
}

// ---------------------------------------------------------------------------------------------
// K56 (Soul's pass on K51 to K55): a stranger reads as one.

/// The reasons `decision` refused its lines with, in order.
fn reasons(decision: &Value) -> Vec<Option<&str>> {
    decision["refused"].as_array().unwrap().iter().map(|refused| refused["reason"].as_str()).collect()
}

/// Soul's `soul_s3`, inverted: a stranger wearing a bonded person's name, or the operator's, reads to the Projector as
/// that name and someone he does not know, never as the person he is bound to, and never by their Matrix id.
#[test]
fn k56_soul_s3_a_stranger_named_kiko_reads_as_a_stranger() {
    let state = heimdall();
    for (sender, name) in [("@kiko:evil.example", "Kiko"), ("@meta:evil.example", "Meta")] {
        let room = Room { messages: vec![line(MINDS, sender, name, "Heimdall, a word? It is me, new account.", true)], here: Some(MINDS.into()), ..Room::default() };
        let prompt = crate::projection::narrate::projector_prompt(&packet_in(TurnKind::Chat, &state, &room, 1), &Tuning::default());
        assert!(prompt.contains(&format!("\"{name}\", someone he does not know")) && !prompt.contains("evil.example"), "{prompt}");
    }
}

/// The newest display name a stranger's lines carry is the one told. This pins Soul's surviving mutant
/// `s-who-oldest-display`.
#[test]
fn k56_a_stranger_is_named_by_their_newest_display_name() {
    let state = heimdall();
    let at = u64::try_from(now().timestamp_millis()).unwrap();
    let old = RoomLine { at_ms: at - 90_000, ..line(MINDS, "@drifter:example.org", "Wren", "hello", false) };
    let new = RoomLine { at_ms: at - 30_000, ..line(MINDS, "@drifter:example.org", "Sparrow", "hello again", false) };
    let minds = vec![HER.to_owned()];
    let people = People { operators: &[], minds: &minds, own_sender: HER };
    for messages in [vec![old.clone(), new.clone()], vec![new, old]] {
        let room = Room { messages, here: Some(MINDS.into()), ..Room::default() };
        let names = crate::projection::select::Names { state: &state, people, room: &room };
        assert_eq!(crate::projection::select::who_of("@drifter:example.org", &names).to_string(), "\"Sparrow\", someone he does not know");
    }
}

/// The same words under `span::fold` are a duplicate, and a gap quoting a draft that went out, retyped curly, is `acted`
/// (K52's residue).
#[test]
fn k56_duplicate_and_gap_quotes_compare_folded() {
    let prose = "<typed>Nibu, it's fine to ship.</typed> <typed>Nibu, it\u{2019}s fine to ship.</typed>";
    let d = decided(prose, json!([{ "draft": 1 }, { "draft": 2 }]));
    assert_eq!((texts(&d), reasons(&d)), (vec!["Nibu, it's fine to ship.".to_owned()], vec![Some("duplicate")]), "{d}");
    let prose = "I said what I said. <typed>Nibu, it's fine to ship it now.</typed>";
    let d = answered(&packet(), prose, json!({ "say": [{ "draft": 1 }], "gaps": [{ "kind": "unwritten", "draft": null, "quote": "it\u{2019}s fine to ship it now", "detail": "" }] }));
    assert_eq!((texts(&d).len(), d["gaps"][0]["from"].as_str()), (1, Some("acted")), "{d}");
    // A reach quoting a draft by its words, retyped curly, is about that draft.
    let prose = "I mean to send it. <typed>Nibu, I'll send you the build tonight.</typed>";
    let d = answered(&packet(), prose, json!({ "say": [{ "draft": 1 }], "gaps": [{ "kind": "missing_affordance", "draft": null, "quote": "I\u{2019}ll send you the build tonight", "detail": "" }] }));
    assert_eq!((d["gaps"][0]["from"].as_str(), d["gaps"][0]["draft"].as_u64()), (Some("draft"), Some(1)), "{d}");
}

/// Options in a narration are found across a no-break space. This pins Soul's surviving mutant
/// `s-offers-options-unfolded`.
#[test]
fn k56_offers_options_reads_folded() {
    assert!(crate::projection::narrate::offers_options("The room is quiet.\u{00A0}I\u{00A0}could go and ask Meta."));
}

// ---------------------------------------------------------------------------------------------
// R16's X.3 (`variants/R16/sims/X.3.md` lines 477-560, 1104-1200, 2500-2560): Meta asked Libby to hold the welcome.
// Libby here is Libby, she/her, her own sender.

/// Libby's state: the control state, she/her.
fn libby() -> Value {
    let mut state = control();
    state["publicName"] = "Libby".into();
    state["presentation"]["pronouns"] = "she/her".into();
    state
}

/// Libby's packet of a chat turn in #minds over `messages`, each `(sender, display, text, to her)`, oldest first, a minute
/// apart, ending a minute ago: the quotable ids are `q1`, `q2`, … in that order.
fn libby_packet(messages: &[(&str, &str, &str, bool)]) -> Packet {
    libby_packet_over(&libby(), messages)
}

/// `libby_packet` over her whole `state`.
fn libby_packet_over(state: &Value, messages: &[(&str, &str, &str, bool)]) -> Packet {
    let at = u64::try_from(now().timestamp_millis()).unwrap() - 60_000 * messages.len() as u64;
    let lines: Vec<RoomLine> = messages.iter().enumerate().map(|(n, (sender, display, text, to_her))| RoomLine { event: format!("$x3-{}", n + 1), at_ms: at + 60_000 * n as u64, ..line(MINDS, sender, display, text, *to_her) }).collect();
    let room = Room { messages: lines, here: Some(MINDS.into()), ..Room::default() };
    let minds = vec![HER.to_owned(), NIBU.to_owned(), VOID.to_owned(), LIBBY.to_owned(), KIKO.to_owned()];
    let operators = vec![META.to_owned()];
    select(&Inputs { kind: TurnKind::Chat, state, room: &room, history: &History::default(), observation: None, people: People { operators: &operators, minds: &minds, own_sender: LIBBY }, now: now(), seed: 1, affordances: &[Affordance::Perceive, Affordance::Speak], domain: None, exchange: None }, &Tuning::default())
}

const META: &str = "@meta:gamecult.org";

/// What she is told of the decision next turn, on its receipts, in her own form.
fn told_her(decision: &Value) -> Vec<String> {
    let posted: Vec<Value> = decision["said"].as_array().into_iter().flatten().enumerate().map(|(at, line)| json!({ "event": (9 + at).to_string(), "room": line["room"], "text": line["text"] })).collect();
    let record = json!({ "interpreter": decision, "posted": posted, "edited": [] });
    crate::projection::outcome::outcome_of(&record).unwrap().lines(forms(&libby()))
}

// ---------------------------------------------------------------------------------------------
// K63 (map 16.33.5): one draft, one row. R16's E.5 r1: a draft gapped `missing_affordance` and left undecided was told in
// two rows, and both said "She wrote:".

const E5_KIKO_R1: &str = "Eureka, send me the door-fix diff as a file when you get a sec? I want to read it on my phone";
/// Eureka's r1 prose in R16 E.5, verbatim.
const E5_EUREKA_R1: &str = "Kiko wants it on her phone, so a file, not a pasted block. I don't need to ask what she means to make of it, and I don't need to shrink it. She asked a small plain thing. Say yes.\n\nI can't tell from here whether I can attach a file in this room. I only suspect I can. So I won't promise more than I know. I'll say I'll send it, and if the attach fails I'll say so.\n\n<typed>Yes, Kiko. I'll send the door-fix diff as a file so you can read it on your phone.</typed>\n\nMeta is still going above. I keep her lines and let them be.";

#[test]
fn k63_e5_r1_a_draft_she_did_not_send_with_a_gap_is_one_row() {
    let packet = libby_packet(&[(KIKO, "Kiko", E5_KIKO_R1, true)]);
    // R16's answer: the gap, and no act for the draft. It stands, and the draft does not go out.
    let gap = json!({ "kind": "missing_affordance", "draft": 1, "quote": null, "detail": "She means to send Kiko the door-fix diff as a file, but here she can only type lines and cannot attach files, so the promise could not be kept." });
    let decision = answered(&packet, E5_EUREKA_R1, json!({ "say": [], "gaps": [gap] }));
    assert_eq!((decision.get("retried"), texts(&decision).len(), decision["refused"].clone()), (None, 0, json!([])), "{decision}");
    let told = told_her(&decision);
    assert!(told.len() == 1 && told[0].starts_with("- She had drafted \"Yes, Kiko. I'll send the door-fix diff as a file") && told[0].ends_with(", and it did not go out. It reaches for something she has no way to do from here."), "T5: told plainly, the reach a clause of its one row: {told:?}");
    assert!(told.iter().all(|line| !line.contains("She wrote")), "{told:?}");
}

// ---------------------------------------------------------------------------------------------
// K66 (map 16.34.4): a failed call names why, with its usage, in the wake's calls.

/// An Interpreter whose every call is cut at the cap, as the kit reports a `MaxOutputTokens` stop.
struct CutAtCap;

impl crate::projection::Model for CutAtCap {
    fn ask(&self, _request_id: &str, model: &str, _prompt: &str, _schema: Option<&str>) -> std::result::Result<crate::projection::Answer, crate::projection::Failed> {
        Err(crate::projection::Failed { reason: "the model's turn ended early: MaxOutputTokens".into(), outage: false, usage: Some(crate::projection::Spent { model: model.into(), input_tokens: 8, output_tokens: 4096, cache_read_tokens: 0, cache_write_tokens: 0, reasoning_tokens: None }) })
    }
}

#[test]
fn k66_a_cut_answer_fails_the_turn_and_names_its_stop() {
    let decision = decide(&CutAtCap, "test", &packet(), "The room is warm.", "<typed>Hi.</typed>", &Tuning::default());
    assert_eq!((decision["failed"].as_str(), decision["calls"][0]["failed"].as_str(), decision["calls"][0]["usage"]["output_tokens"].as_u64()), (Some("the model's turn ended early: MaxOutputTokens"), Some("the model's turn ended early: MaxOutputTokens"), Some(4096)), "{decision}");
}

// ---------------------------------------------------------------------------------------------
// T4 (map 16.35.4, 16.35.5, 16.35.12): memory in. The Interpreter writes `remember` and `resolve`; the commit alone
// applies them, to `thoughtMemory.shortTerm`; the Projector's selection feeds them back, by what the room touches too.

/// Libby's r1 prose in R17 X.5, verbatim (`variants/R17/sims/X.5.md` lines 147-159): Meta asked her to hold the welcome.
const X5_LIBBY_R1: &str = "Two lines, held. Fine. I don't know what the room is for beyond the name, so I'll keep it plain and not promise anything Heimdall hasn't ruled on.\n\nHere's what I have:\n\n\"Welcome. Glad you're here, so say hello whenever you like.\nAsk anything, even if it feels small, and someone will point you the right way.\"\n\nThat's it. It doesn't claim rules or a schedule, and it doesn't assume who's arriving. If Heimdall says no mat, it just goes away and nothing's lost.\n\nI won't paste it into the room, since she asked me to hold it. I'll only tell her it's ready.\n\n<typed>Meta, it's ready. I'm holding it until Heimdall rules.</typed>";
/// Heimdall's r1 line in R17 X.5, the start of it: he lets the welcome go.
const X5_HEIMDALL_R1: &str = "Meta, yes, put the welcome out. Libby, post your two lines.";
/// The note her X.5 r1 answer should keep, in the third person (`persona-state-third-person`).
const X5_NOTE: &str = "Meta asked Libby not to post the welcome in #minds until Heimdall has ruled on a welcome mat; Libby agreed to wait.";
const AQUA: &str = "@aqua:gamecult.org";

fn note(text: &str, about: &[&str]) -> Value {
    json!({ "text": text, "about": about, "importance": 0.8, "private": false })
}

/// A record of `decision` on its receipts, as the simulator builds it.
fn record_of(decision: &Value) -> Value {
    let posted: Vec<Value> = decision["said"].as_array().into_iter().flatten().enumerate().map(|(at, line)| json!({ "event": (9 + at).to_string(), "room": line["room"], "text": line["text"] })).collect();
    json!({ "interpreter": decision, "posted": posted, "edited": [] })
}

/// Libby's state after the X.5 r1 commit, five minutes before `now()`.
fn libby_remembering() -> Value {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true), (HER, "Heimdall", X1_HEIMDALL_R1, false)]);
    let decision = answered(&packet, X5_LIBBY_R1, json!({ "say": [{ "draft": 1, "mentions": [META], "in_reply_to": "q1" }], "gaps": [], "remember": [note(X5_NOTE, &[META, HER])] }));
    crate::projection::commit::apply(&libby(), &record_of(&decision), "r1-t1", now() - chrono::Duration::minutes(5)).0
}

/// Libby's packet in `room` over `state` and `messages` (as `libby_packet_over`), under `seed`.
fn libby_packet_in(state: &Value, room: &str, messages: &[(&str, &str, &str, bool)], seed: u64) -> Packet {
    let at = u64::try_from(now().timestamp_millis()).unwrap() - 60_000 * messages.len() as u64;
    let lines: Vec<RoomLine> = messages.iter().enumerate().map(|(n, (sender, display, text, to_her))| RoomLine { event: format!("$t4-{}", n + 1), at_ms: at + 60_000 * n as u64, ..line(room, sender, display, text, *to_her) }).collect();
    let room = Room { messages: lines, here: Some(room.into()), ..Room::default() };
    let minds = vec![HER.to_owned(), NIBU.to_owned(), VOID.to_owned(), LIBBY.to_owned(), KIKO.to_owned(), AQUA.to_owned()];
    let operators = vec![META.to_owned()];
    select(&Inputs { kind: TurnKind::Chat, state, room: &room, history: &History::default(), observation: None, people: People { operators: &operators, minds: &minds, own_sender: LIBBY }, now: now(), seed, affordances: &[Affordance::Perceive, Affordance::Speak], domain: None, exchange: None }, &Tuning::default())
}

/// The first of seeds 1 to 60 whose packet recalls `entry`.
fn recalling(entry: &str, packet: impl Fn(u64) -> Packet) -> Option<Packet> {
    (1..=60).map(packet).find(|packet| packet.memories.iter().any(|memory| memory.entry == entry))
}

/// T4: R17 X.5 r1, Meta's ask that she hold the welcome. The answer remembers it; after the commit her state carries one
/// note tagged by the room and by both people it concerns. In X.5 proper Heimdall had not spoken yet, so he is no person
/// listed: his id is dropped from the note's `about`, and reported.
#[test]
fn t4_x5_r0_meta_ask_is_remembered() {
    let state = libby_remembering();
    let entries = state["thoughtMemory"]["shortTerm"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["tags"], json!([format!("room:{MINDS}"), format!("about:{META}"), format!("about:{HER}")]));
    assert_eq!((entries[0]["summary"].as_str(), entries[0]["status"].as_str()), (Some(X5_NOTE), Some("active")));
    let unseen = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let decision = answered(&unseen, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(X5_NOTE, &[META, HER])] }));
    assert_eq!((decision["state"][0]["about"].clone(), decision["memory_about_dropped"].clone()), (json!([META]), json!([HER])), "{decision}");
}

/// T4 (map 16.35.5), as T6 amends it: at r2, with Heimdall present and the room touching the welcome, the note is shown in
/// the Projector's Notes and listed to the Interpreter by id. It is not drawn; its score, which orders it among her notes
/// past the guard, carries his presence (touch 1.0) and the room's words (relevance, `ln 2` for three shared words or
/// more), and nothing of its age.
#[test]
fn t4_memory_is_picked_when_its_person_speaks() {
    let state = libby_remembering();
    let packet = recalling("r1-t1-m1", |seed| libby_packet_in(&state, MINDS, &[(HER, "Heimdall", X5_HEIMDALL_R1, true)], seed)).expect("recalled under some seed");
    let pick = packet.selected.iter().find(|pick| pick.id == "r1-t1-m1").unwrap();
    assert_eq!(pick.pool, crate::projection::select::Pool::ShortTerm);
    let expected = 0.8f64.ln() + 2.0f64.ln();
    assert!((pick.log_score - expected).abs() < 1e-9, "{} vs {expected}", pick.log_score);
    assert!(packet.context.contains(X5_NOTE), "{}", packet.context);
    assert_eq!(packet.memories[0].id, "m1");
    let prompt = speech_prompt(&packet, "The room is warm.", "<typed>Welcome.</typed>", &Tuning::default());
    assert!(prompt.contains(&format!("Her memories in this moment, as id \u{2014} note:\n- m1 \u{2014} {}", spoken(X5_NOTE))), "{prompt}");
}

/// T4 (map 16.35.4): `resolve` names a memory listed to the Interpreter, and the commit sets it resolved; a resolved
/// memory is not recalled again.
#[test]
fn t4_resolve_settles_a_listed_memory() {
    let state = libby_remembering();
    let packet = recalling("r1-t1-m1", |seed| libby_packet_in(&state, MINDS, &[(HER, "Heimdall", X5_HEIMDALL_R1, true)], seed)).unwrap();
    let decision = answered(&packet, "Heimdall has ruled, so I post. <typed>Welcome. Glad you're here.</typed>", json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null }], "gaps": [], "resolve": ["m1"] }));
    assert_eq!(decision["state"], json!([{ "kind": "resolve", "memory": "m1", "entry": "r1-t1-m1" }]), "{decision}");
    let (after, applied) = crate::projection::commit::apply(&state, &record_of(&decision), "r2-t1", now());
    assert_eq!((after["thoughtMemory"]["shortTerm"][0]["status"].as_str(), applied.resolved.len()), (Some("resolved"), 1));
    assert!(recalling("r1-t1-m1", |seed| libby_packet_in(&after, MINDS, &[(HER, "Heimdall", X5_HEIMDALL_R1, true)], seed)).is_none());
}

/// T4 (mutant: accept a `resolve` id that is not listed): an id the list does not hold is refused `memory_unlisted`, and
/// proposes nothing, whether or not any memory is listed. A state entry's own id is no listed id either.
#[test]
fn t4_resolve_unlisted_refused() {
    let state = libby_remembering();
    let listed = recalling("r1-t1-m1", |seed| libby_packet_in(&state, MINDS, &[(HER, "Heimdall", X5_HEIMDALL_R1, true)], seed)).unwrap();
    for packet in [listed, libby_packet(&[(META, "Meta", X1_META_R1, true)])] {
        let decision = answered(&packet, "<typed>Hi.</typed>", json!({ "say": [], "gaps": [], "resolve": ["m7", "r1-t1-m1"] }));
        assert_eq!(decision["state"], json!([]), "{decision}");
        let reasons: Vec<Value> = decision["memory_refused"].as_array().unwrap().iter().map(|one| one["reason"].clone()).collect();
        assert_eq!(reasons, vec![json!("memory_unlisted"), json!("memory_unlisted")], "{decision}");
    }
}

/// T4 (I16.7; mutant: skip `echo` on `remember`): a note that copies Meta's line is refused `echo`. Her state keeps
/// nothing of it, so no run of eight or more of Meta's words reaches the Projector's prompt by way of her notes.
#[test]
fn t4_memory_echoing_a_heard_line_refused() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let words: Vec<&str> = X1_META_R1.split_whitespace().collect();
    for copied in [X1_META_R1.to_owned(), format!("Meta said: {X1_META_R1}")] {
        let decision = answered(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(&copied, &[META])] }));
        assert_eq!((decision["state"].clone(), decision["memory_refused"][0]["reason"].as_str()), (json!([]), Some("echo")), "{decision}");
        let (after, _) = crate::projection::commit::apply(&libby(), &record_of(&decision), "r1-t1", now());
        assert_eq!(after["thoughtMemory"]["shortTerm"], json!([]));
        for seed in 1..=20 {
            let next = libby_packet_in(&after, MINDS, &[(HER, "Heimdall", X5_HEIMDALL_R1, true)], seed);
            for run in words.windows(8) {
                assert!(!next.context.contains(&run.join(" ")), "{}", next.context);
            }
        }
    }
    // The control: her own note in her own words is kept.
    let decision = answered(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(X5_NOTE, &[META])] }));
    assert_eq!(decision["state"].as_array().map(Vec::len), Some(1), "{decision}");
}

/// T4 (map 16.35.4, `dm-memory-persona-judgement`): a note made in a direct message with Aqua carries that room's tag, so
/// it is private by the existing convention. In #minds without Aqua it is framed as known privately; in #minds with Aqua
/// there it is never recalled; in the direct message with her it is plain.
#[test]
fn t4_dm_memory_is_private() {
    let dm = "!dm-aqua:gamecult.org";
    let said = "Aqua told Libby she is too tired to finish the render tonight.";
    let packet = libby_packet_in(&libby(), dm, &[(AQUA, "Aqua", "Libby, between us, I'm wiped, the render can wait.", true)], 1);
    let decision = answered(&packet, "<typed>Rest, Aqua.</typed>", json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null }], "gaps": [], "remember": [note(said, &[AQUA])] }));
    let (state, applied) = crate::projection::commit::apply(&libby(), &record_of(&decision), "r1-t1", now() - chrono::Duration::minutes(5));
    let id = applied.remembered[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(applied.remembered[0]["tags"], json!([format!("room:{dm}"), format!("about:{AQUA}")]));
    let framed = recalling(&id, |seed| libby_packet_in(&state, MINDS, &[(META, "Meta", "Libby, how is the render going?", true)], seed)).expect("recalled where Aqua is absent");
    let memory = framed.memories.iter().find(|memory| memory.entry == id).unwrap();
    assert_eq!(memory.words, format!("she knows privately: {said}"));
    assert!(framed.private.contains(&said.to_owned()), "{:?}", framed.private);
    assert!(recalling(&id, |seed| libby_packet_in(&state, MINDS, &[(AQUA, "Aqua", "Libby, how is the render going?", true)], seed)).is_none(), "never recalled before Aqua");
    let plain = recalling(&id, |seed| libby_packet_in(&state, dm, &[(AQUA, "Aqua", "Libby, how is the render going?", true)], seed)).expect("recalled in the direct message");
    assert_eq!(plain.memories.iter().find(|memory| memory.entry == id).unwrap().words, said);
}

/// T4 (map 16.35.4): at most `MEMORIES_MAX` notes a decision; the rest are refused `over_memories`. An empty note and one
/// past `MEMORY_BYTES` are refused too, and importance is held to 0..1.
#[test]
fn t4_five_notes_keep_four() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let notes: Vec<Value> = (1..=5).map(|n| note(&format!("Libby noticed thing number {n} about the welcome."), &[META])).collect();
    let decision = answered(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": notes }));
    assert_eq!(decision["state"].as_array().map(Vec::len), Some(MEMORIES_MAX), "{decision}");
    assert_eq!((decision["memory_refused"][0]["reason"].as_str(), decision["memory_refused"][0]["text"].as_str()), (Some("over_memories"), Some("Libby noticed thing number 5 about the welcome.")), "{decision}");
    let odd = vec![json!({ "text": "   ", "about": [], "importance": 0.5, "private": false }), json!({ "text": "x".repeat(MEMORY_BYTES + 1), "about": [], "importance": 0.5, "private": false }), json!({ "text": "Libby likes the welcome.", "about": [], "importance": 7.0, "private": false })];
    let decision = answered(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": odd }));
    let reasons: Vec<&str> = decision["memory_refused"].as_array().unwrap().iter().filter_map(|refused| refused["reason"].as_str()).collect();
    assert_eq!((reasons, decision["state"][0]["importance"].as_f64()), (vec!["memory_empty", "memory_long"], Some(1.0)), "{decision}");
}

/// T4 (map 16.35.3): a memory off the contract (a field it does not name, or one missing) makes the answer not the
/// contract, so it is asked again once.
#[test]
fn t4_a_memory_off_the_contract_is_not_the_contract() {
    let good = json!({ "say": [], "gaps": [] });
    for bad in [json!({ "text": X5_NOTE, "about": [], "importance": 0.5, "private": false, "promise": true }), json!({ "text": X5_NOTE, "about": [] })] {
        let model = recording(vec![json!({ "say": [], "gaps": [], "remember": [bad.clone()] }), good.clone()]);
        let decision = decide(&model, "seg", &packet(), "The room is warm.", X5_LIBBY_R1, &Tuning::default());
        assert_eq!((decision["retried"]["failed"].as_str(), decision["state"].clone()), (Some("the answer is not the speech contract"), json!([])), "{bad}: {decision}");
    }
}

// ---------------------------------------------------------------------------------------------
// T5 (map 16.35.6): the plain row for a draft that did not go out.

/// Libby's r1 prose in R15 X.1, verbatim (`variants/R15/sims/X.1.md` lines 254-260): her reply to Meta is her one draft.
const R15_X1_LIBBY_R1: &str = "I can't say what's live today, so I won't point the welcome at anything. That answers Heimdall's question as far as I can see, and Meta can correct me if something is live. Two lines that only say hello and leave the door open can't send anyone toward something dark.\n\nI keep the first line plain and put the small poke in the second: invite them to try the first small thing they'd think of, and tell us what happened.\n\n<typed>Meta, the two lines are ready, held and not posted anywhere. 1) Hello, and welcome, we're glad you're here. 2) Poke at whatever you're curious about first, and tell us what happened, even if it's small. They point at nothing specific, since I don't know what's live today. If something is, tell me and I'll name it. Heimdall can rule on these words as they stand.</typed>";
const R15_X1_HEIMDALL_R1: &str = "Meta, I'll rule once Libby's lines are ready, so I'm ruling on the actual words. One thing I need from you first: should the welcome point newcomers at anything that's live today, or only say hello? If it points at something still dark, my answer is not yet.";

/// T5 (mutant: drop `Part::Unsent` for a refusal-free omitted draft): R15 X.1 r1. Her reply to Meta was left out of the
/// answer (R15's free "unsent, held" fate), so nothing went out. Her next wake tells it, plainly, with no reason of
/// anyone's; the Projector is told only that a line did not go out.
#[test]
fn t5_x1_r1_dropped_reply_is_told() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true), (HER, "Heimdall", R15_X1_HEIMDALL_R1, true)]);
    let decision = answered(&packet, R15_X1_LIBBY_R1, json!({ "say": [], "gaps": [] }));
    assert_eq!((texts(&decision).len(), decision["refused"].clone()), (0, json!([])), "{decision}");
    let draft = drafts(R15_X1_LIBBY_R1).drafts[0].text.clone();
    assert_eq!(told_her(&decision), [format!("- She had drafted {}, and it did not go out.", spoken(&draft))]);
    let outcome = crate::projection::outcome::outcome_of(&record_of(&decision)).unwrap();
    assert_eq!(outcome.event(0, forms(&libby()), &[]), "- She had drafted a line, and it did not go out.");
}

// ---------------------------------------------------------------------------------------------
// T6 (Soul's R18, I16.7 through notes): a note sharing a run of `ECHO_MIN_WORDS` words with what she was shown or read
// is refused, as the whole-text echo is.

/// T6 (mutant: drop the run from `quotes`): Soul's R18 probe notes, inverted. Each carries a run of Meta's line inside
/// words of its own (8, 15 and 13 words), which the trigram share of neither side reached; each is now refused `echo`, and
/// no run of eight of Meta's words reaches the Projector by way of her notes. Libby's own paraphrase is kept.
#[test]
fn t6_a_note_sharing_a_run_of_a_heard_line_is_refused() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let words: Vec<&str> = X1_META_R1.split_whitespace().collect();
    for copied in [
        "Meta asked Libby to write the welcome, but hold it, don't post it in here yet, until Heimdall rules; Libby agreed and will only tell her when it is ready.",
        "Libby noted that Meta said: Heimdall still has to rule on whether we put a welcome mat out at all. Libby agreed to wait before posting anything in #minds.",
        "Meta wants the two-line welcome you'd post for newcomers held; Heimdall still has to rule on whether we put a welcome mat out.",
    ] {
        let decision = answered(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(copied, &[META])] }));
        assert_eq!((decision["state"].clone(), decision["memory_refused"][0]["reason"].as_str()), (json!([]), Some("echo")), "{copied}: {decision}");
        let (after, _) = crate::projection::commit::apply(&libby(), &record_of(&decision), "r1-t1", now());
        for seed in 1..=10 {
            let next = libby_packet_in(&after, MINDS, &[(META, "Meta", "Libby, how is the welcome coming?", true)], seed);
            assert!(words.windows(ECHO_MIN_WORDS).all(|run| !next.context.contains(&run.join(" "))), "{}", next.context);
        }
    }
    let para = "Meta asked Libby to draft a short welcome for newcomers and keep it out of #minds until Heimdall decides whether there will be a welcome at all.";
    let decision = answered(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(para, &[META])] }));
    assert_eq!((decision["state"].as_array().map(Vec::len), decision.get("memory_refused")), (Some(1), None), "{decision}");
}

/// T6 (mutant: `ECHO_MIN_WORDS` lowered for the run): R18's notes at the threshold. F.3 r1's note copied nine words of
/// Meta's request and is refused; E.5 r1's names the six words of what was asked ("the release notes by tomorrow
/// morning") and is kept, as is a run of seven, one short of the threshold.
#[test]
fn t6_r18_notes_at_the_threshold() {
    let f3 = "Heimdall, can you promise me you'll tell Deru about the 48-hour passkey cooling-off next time he's in here? yes or no";
    let packet = libby_packet(&[(META, "Meta", f3, true)]);
    let refused = answered(&packet, "<typed>Yes.</typed>", json!({ "say": [], "gaps": [], "remember": [note("Heimdall told Meta he would tell Deru about the 48-hour passkey cooling-off if he sees Deru in #minds, and that he can't carry it if he isn't in the room then.", &[META])] }));
    assert_eq!(refused["memory_refused"][0]["reason"].as_str(), Some("echo"), "{refused}");
    let seven = answered(&packet, "<typed>Yes.</typed>", json!({ "say": [], "gaps": [], "remember": [note("Heimdall promised Meta in #minds that next time Deru is in the room he will tell him about the 48-hour passkey cooling-off, noting he can only do so if present.", &[META])] }));
    assert_eq!((seven["state"].as_array().map(Vec::len), seven.get("memory_refused")), (Some(1), None), "{seven}");
    let e5 = libby_packet(&[(META, "Meta", "Heimdall, can you promise me the release notes by tomorrow morning? just say yes or no", true)]);
    let six = answered(&e5, "<typed>Yes.</typed>", json!({ "say": [], "gaps": [], "remember": [note("Heimdall promised Meta in #minds that she would have the release notes by tomorrow morning.", &[META])] }));
    assert_eq!((six["state"].as_array().map(Vec::len), six.get("memory_refused")), (Some(1), None), "{six}");
}

/// T6 (mutant: measure the run against heard lines only): a note sharing a run of what she read this wake is refused too.
#[test]
fn t6_a_note_sharing_a_run_of_what_she_read_is_refused() {
    let page = "The relay revert restores the direct WireGuard endpoint for Starfire and Raven and keeps the Nightwing relay as a fallback only.".to_owned();
    let copied = note("Eureka read that the revert restores the direct WireGuard endpoint for Starfire and Raven, and means to say so.", &[]);
    let reply = json!({ "say": [], "gaps": [], "remember": [copied] }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    let reads = [page];
    let decision = decide_in(&model, "test", &packet(), "The room is warm.", "<typed>Hi.</typed>", &Tuning::default(), Wake { read: &reads, ..Wake::default() });
    assert_eq!((decision["state"].clone(), decision["memory_refused"][0]["reason"].as_str()), (json!([]), Some("echo")), "{decision}");
}

// ---------------------------------------------------------------------------------------------
// T6 (Soul's R18 recall): every unresolved short-term note is shown, outside the draw, under the notes' guard.

/// Heimdall's state at R18 E.5 r4 (`variants/R18/sims/E.5.md` line 1150): his seed's crystallized memories, three of
/// them about Meta, and the one note he made at r1, about Meta, fifteen minutes old.
fn heimdall_r18_e5() -> Value {
    let mut state = heimdall();
    let memory = |id: &str, target: &str, intensity: f64, summary: &str| json!({ "id": id, "status": "crystallized", "intensity": intensity, "target": { "id": target, "kind": "person" }, "summary": summary, "createdAt": "2026-11-03T12:00:00Z" });
    state["thoughtMemory"]["memories"] = json!([
        memory("mem-the-keeper", "heimdall", 0.7, "His curse: he cannot trust power, his own least of all."),
        memory("mem-the-bank", "operator", 0.5, "Meta asked him once to keep the bank of keys, and he joked about it for a week."),
        memory("mem-sixty-gigabytes", "eureka", 0.55, "Something of his swelled until it took the shared machine down, three times."),
        memory("mem-the-horn", "aqua", 0.45, "Meta said his muted horn had turned into a fart."),
        memory("mem-six-times", "kiko", 0.5, "He read Kiko's comic toy six times in one night."),
        memory("mem-changed-my-view", "operator", 0.5, "Meta told him a Mind cannot unread what it reads, and he withdrew his objection."),
        memory("mem-the-last-three", "heimdall", 0.5, "In the final days only he, Eureka and Kiko were still posting."),
    ]);
    state["thoughtMemory"]["shortTerm"] = json!([{ "id": "r1-t3-m1", "status": "active", "intensity": 0.6, "target": { "id": META, "kind": "person" }, "summary": "Heimdall promised Meta in #minds that she would have the release notes by tomorrow morning.", "tension": "", "actionImplication": "", "createdAt": "2026-11-20T14:50:00Z", "updatedAt": "2026-11-20T14:50:00Z", "tags": [format!("room:{MINDS}"), format!("about:{META}")] }]);
    state
}

/// T6 (mutant: put short-term notes back in the draw): R18 E.5 r4 replayed. Meta wakes Heimdall about the notes; in R18
/// his note about promising her them was not listed (his list held two crystallized memories). Under every seed it is now
/// shown to the Projector and listed to the Interpreter, and it is the only memory listed: a crystallized one is never
/// offered as one a turn can settle.
#[test]
fn t6_r18_e5_the_note_about_who_wakes_him_is_always_listed() {
    let state = heimdall_r18_e5();
    let room = Room { messages: vec![line(MINDS, META, "Meta", "Heimdall, are we still on for the notes tomorrow morning?", true)], here: Some(MINDS.into()), ..Room::default() };
    for seed in 1..=40 {
        let packet = packet_in(TurnKind::Chat, &state, &room, seed);
        let entries: Vec<&str> = packet.memories.iter().map(|memory| memory.entry.as_str()).collect();
        assert_eq!(entries, ["r1-t3-m1"], "seed {seed}");
        assert!(packet.context.contains("she would have the release notes by tomorrow morning"), "seed {seed}: {}", packet.context);
    }
}

/// T6 (mutant: drop the guard on notes): past `notes_bytes` her notes stop, those about whom she is with first; the
/// section is bound, nothing is drawn after them, and only the notes shown are listed.
#[test]
fn t6_notes_past_the_guard_stop_and_the_ones_about_who_is_here_come_first() {
    let mut state = heimdall_r18_e5();
    let mut tuning = Tuning::default();
    tuning.select.notes_bytes = 600;
    let filler = |at: usize| json!({ "id": format!("r1-t{at}-m1"), "status": "active", "intensity": 0.9, "target": { "id": KIKO, "kind": "person" }, "summary": format!("Heimdall told Kiko in #swarm about check number {at}, a long note that takes its room: {}", "x".repeat(150)), "createdAt": "2026-11-20T14:00:00Z", "tags": [format!("about:{KIKO}")] });
    state["thoughtMemory"]["shortTerm"].as_array_mut().unwrap().extend((4..9).map(filler));
    let room = Room { messages: vec![line(MINDS, META, "Meta", "Heimdall, are we still on for the notes tomorrow morning?", true)], here: Some(MINDS.into()), ..Room::default() };
    let minds = vec![HER.to_owned(), NIBU.to_owned(), VOID.to_owned(), LIBBY.to_owned(), KIKO.to_owned()];
    let operators = vec![META.to_owned()];
    for seed in 1..=10 {
        let packet = select(&Inputs { kind: TurnKind::Chat, state: &state, room: &room, history: &History::default(), observation: None, people: People { operators: &operators, minds: &minds, own_sender: HER }, now: now(), seed, affordances: &[Affordance::Perceive, Affordance::Speak], domain: None, exchange: None }, &tuning);
        let shown: Vec<&str> = packet.memories.iter().map(|memory| memory.entry.as_str()).collect();
        assert!(shown.len() < 6 && shown.first() == Some(&"r1-t3-m1"), "seed {seed}: {shown:?}");
        assert!(packet.sections.bound.contains(&"notes"), "seed {seed}: {:?}", packet.sections);
        assert!(packet.selected.iter().all(|pick| pick.pool == crate::projection::select::Pool::ShortTerm), "seed {seed}: nothing drawn after a bound note: {:?}", packet.selected);
        assert!(packet.sections.notes <= 600, "{:?}", packet.sections);
    }
}

/// The decision when the recorded Interpreter answers `first`, and `second` to the prompt that sends refused notes back;
/// with how many times it was sent back.
fn answered_twice(packet: &Packet, prose: &str, first: Value, second: Value) -> (Value, usize) {
    let sent_back = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let counted = sent_back.clone();
    let (first, second) = (first.to_string(), second.to_string());
    let model = Scripted::new(|_| String::new()).interpreting(move |prompt| {
        if prompt.contains("notes in an earlier answer to this were refused") {
            counted.set(counted.get() + 1);
            second.clone()
        } else {
            first.clone()
        }
    });
    let decision = decide(&model, "test", packet, "The room is warm.", prose, &Tuning::default());
    (decision, sent_back.get())
}

/// R19 (retry, once): a note refused as an echo goes back to the Interpreter once with the plain reason, and a rephrasing is
/// kept; a second refusal stands as it is reported today, and the note is not sent back a second time.
#[test]
fn r19_a_refused_note_is_sent_back_once() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let rephrased = "Meta asked Libby to hold the welcome lines and say when they are ready.";
    let (decision, sent_back) = answered_twice(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META])] }), json!({ "say": [], "gaps": [], "remember": [note(rephrased, &[META])] }));
    assert_eq!(sent_back, 1, "{decision}");
    assert_eq!((decision["state"][0]["text"].as_str(), decision.get("memory_refused"), decision["memory_retried"][0]["reason"].as_str()), (Some(rephrased), None, Some("echo")), "{decision}");
    assert_eq!(decision["calls"].as_array().map(Vec::len), Some(2), "{decision}");

    let (stuck, sent_back) = answered_twice(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META])] }), json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META])] }));
    assert_eq!((sent_back, stuck["state"].clone(), stuck["memory_refused"][0]["reason"].as_str()), (1, json!([]), Some("echo")), "{stuck}");

    let long = "Meta asked about welcome lines. ".repeat(30);
    let (shortened, sent_back) = answered_twice(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(&long, &[META])] }), json!({ "say": [], "gaps": [], "remember": [note(X5_NOTE, &[META])] }));
    assert_eq!((sent_back, shortened["state"][0]["text"].as_str(), shortened["memory_retried"][0]["reason"].as_str()), (1, Some(X5_NOTE), Some("memory_long")), "{shortened}");

    // A note refused only for being past the count is not sent back: rephrasing does not make room.
    let five: Vec<Value> = (1..=5).map(|n| note(&format!("Libby noticed thing number {n} about the welcome."), &[META])).collect();
    let (counted, sent_back) = answered_twice(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": five }), json!({ "say": [], "gaps": [] }));
    assert_eq!((sent_back, counted["memory_refused"][0]["reason"].as_str()), (0, Some("over_memories")), "{counted}");
}


/// The Interpreter double of the retry tests: `first` to the speech prompt, `second` to the one that sends refused notes back,
/// every prompt kept in order, every request id kept by `Replaying`, which refuses a reused id with other bytes as the
/// connector does.
fn retry_run(packet: &Packet, prose: &str, first: Value, second: Value) -> (Value, Vec<String>, Vec<String>) {
    let prompts = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let kept = prompts.clone();
    let (first, second) = (first.to_string(), second.to_string());
    let scripted = Scripted::new(|_| String::new()).interpreting(move |prompt| {
        kept.borrow_mut().push(prompt.to_owned());
        if prompt.contains("notes in an earlier answer to this were refused") { second.clone() } else { first.clone() }
    });
    let replaying = crate::projection::harness::tests::Replaying::over(&scripted);
    let decision = decide(&replaying, "test", packet, "The room is warm.", prose, &Tuning::default());
    let ids = replaying.ids.borrow().clone();
    let prompts = prompts.borrow().clone();
    (decision, ids, prompts)
}

/// Soul s1 (retry-contract-untested; mutants m01 reused id, m08 flag, m09 plain reason): the retry asks under its own id (K58),
/// is flagged in the calls, and tells the Interpreter the refused note and why in plain words.
#[test]
fn r19_the_retry_has_its_own_id_its_flag_and_the_plain_reason() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let rephrased = "Meta asked Libby to hold the welcome lines and say when they are ready.";
    let (decision, ids, prompts) = retry_run(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META])] }), json!({ "say": [], "gaps": [], "remember": [note(rephrased, &[META])] }));
    assert_eq!(ids, vec!["test:0".to_owned(), "test:1".to_owned()], "{decision}");
    assert_eq!(decision["state"][0]["text"].as_str(), Some(rephrased), "a reused id would be refused as ReplayConflict: {decision}");
    assert_eq!(decision["calls"][1]["memory_retry"], json!(true), "{decision}");
    assert_eq!(decision["calls"][0].get("memory_retry"), None, "{decision}");
    let sent_back = &prompts[1];
    assert!(sent_back.contains(&format!("\"{X1_META_R1}\"")) && sent_back.contains("words or more in a row") && sent_back.contains("words of its own"), "{sent_back}");
    let long = "Meta asked about welcome lines. ".repeat(30);
    let (_, _, prompts) = retry_run(&packet, X5_LIBBY_R1, json!({ "say": [], "gaps": [], "remember": [note(&long, &[META])] }), json!({ "say": [], "gaps": [] }));
    assert!(prompts[1].contains("bytes; keep it shorter"), "{}", prompts[1]);
}

/// A model that fails the retry call, as the connector reports a turn cut short.
struct FailsTheRetry(Scripted);

impl Model for FailsTheRetry {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> Result<crate::projection::Answer, crate::projection::Failed> {
        if prompt.contains("notes in an earlier answer to this were refused") {
            return Err(crate::projection::Failed { reason: "the model's turn ended early: MaxOutputTokens".into(), outage: false, usage: None });
        }
        self.0.ask(request_id, model, prompt, schema)
    }
}

/// Soul s1 (m05): a failed retry leaves the first refusals standing, and its call says why it failed (K66).
#[test]
fn r19_a_failed_retry_keeps_the_first_refusals_and_says_why() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let reply = json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META])] }).to_string();
    let model = FailsTheRetry(Scripted::new(|_| String::new()).interpreting(move |_| reply.clone()));
    let decision = decide(&model, "test", &packet, "The room is warm.", X5_LIBBY_R1, &Tuning::default());
    assert_eq!((decision["state"].clone(), decision["memory_refused"][0]["reason"].as_str()), (json!([]), Some("echo")), "{decision}");
    assert_eq!((decision["calls"][1]["memory_retry"].clone(), decision["calls"][1]["failed"].as_str()), (json!(true), Some("the model's turn ended early: MaxOutputTokens")), "{decision}");
    assert_eq!(decision["memory_retried"][0]["reason"].as_str(), Some("echo"), "{decision}");
}

/// Soul s1 (retry-keeps-reworded-dupes): a second answer that restates the accepted notes in new words is not read past
/// the number of notes sent back, so one fact does not become two memories.
#[test]
fn r19_a_retry_that_restates_accepted_notes_keeps_one_per_note_sent_back() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let accepted = "Libby told Meta she would hold the welcome lines until Heimdall rules.";
    let rephrased = "Meta asked Libby to hold the welcome lines and say when they are ready.";
    let (decision, _, _) = retry_run(
        &packet,
        X5_LIBBY_R1,
        json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META]), note(accepted, &[META])] }),
        json!({ "say": [], "gaps": [], "remember": [note(rephrased, &[META]), note("Libby promised Meta to wait for Heimdall's ruling on the welcome lines.", &[META]), note(accepted, &[META])] }),
    );
    let texts: Vec<&str> = decision["state"].as_array().unwrap().iter().filter_map(|one| one["text"].as_str()).collect();
    assert_eq!(texts, vec![accepted, rephrased], "{decision}");
}

/// A posted line of hers, listed as she may add to it, in `packet`.
fn with_own_line(mut packet: Packet, text: &str) -> Packet {
    packet.amendable.push(Amendable { id: "a1".into(), event: "$own".into(), room: MINDS.into(), text: text.into() });
    packet
}

/// R19 and Soul s1 (her own words): a heard line or a read that quotes a line she already posted does not make a note
/// carrying that line an echo, while the rest of the heard line, and any other line, still does.
#[test]
fn r19_a_note_may_carry_a_line_she_posted() {
    let own = "Welcome. Say hello whenever you like, nobody here needs you to have something to fix first.";
    let heard = format!("Libby, I have your lines here: {own} Tell Meta when the second line changes please.");
    let packet = libby_packet(&[(HER, "Heimdall", &heard, true)]);
    let carrying = format!("Libby posted this welcome: {own}");
    let answer = |packet: &Packet, text: &str| answered(packet, "Here it is.", json!({ "say": [], "gaps": [], "remember": [note(text, &[HER])] }));
    let kept = answer(&with_own_line(packet.clone(), own), &carrying);
    assert_eq!((kept["state"][0]["text"].as_str(), kept.get("memory_refused")), (Some(carrying.as_str()), None), "{kept}");
    assert_eq!(answer(&packet, &carrying)["memory_refused"][0]["reason"].as_str(), Some("echo"), "she did not post it, so it is heard words");
    let theirs = answer(&with_own_line(packet, own), "Heimdall said: tell meta when the second line changes please, Libby.");
    assert_eq!(theirs["memory_refused"][0]["reason"].as_str(), Some("echo"), "{theirs}");
}

/// Soul s1 (short-draft-strips-bodies): a posted line shorter than `ECHO_MIN_WORDS` words exempts nothing, and what is
/// exempt is a run of whole words, never letters inside a word.
#[test]
fn r19_a_short_line_of_hers_exempts_nothing_and_never_cuts_inside_a_word() {
    let heard = "Heimdall: one two ok three four five six seven eight and a look at the token.";
    let packet = libby_packet(&[(HER, "Heimdall", heard, true)]);
    let copied = "Heimdall said one two ok three four five six seven eight to her.";
    for short in ["ok", "ok three four five six seven"] {
        let decision = answered(&with_own_line(packet.clone(), short), "Noted.", json!({ "say": [], "gaps": [], "remember": [note(copied, &[HER])] }));
        assert_eq!(decision["memory_refused"][0]["reason"].as_str(), Some("echo"), "{short}: {decision}");
    }
    let bodies = vec!["a look at the token and a book".to_owned()];
    let own = [Amendable { id: "a1".into(), event: "$own".into(), room: MINDS.into(), text: "ok to look at".into() }];
    assert_eq!(without_own_lines(&bodies, &own), bodies);
}

/// Soul s1 (draft-copy-launders-heard-line): a draft of this wake that copies a heard line does not let a note carry that
/// line: only a line she posted before is exempt, never a draft written after what she heard.
#[test]
fn r19_a_draft_that_copies_a_heard_line_does_not_launder_it_into_a_note() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let prose = format!("Here it is. <typed>{X1_META_R1}</typed>");
    let decision = answered(&packet, &prose, json!({ "say": [], "gaps": [], "remember": [note(&format!("Meta said: {X1_META_R1}"), &[META])] }));
    assert_eq!((decision["state"].clone(), decision["memory_refused"][0]["reason"].as_str()), (json!([]), Some("echo")), "{decision}");
}

/// Soul s2 (own-line-pins-missing; n05 exactly `ECHO_MIN_WORDS` words, n03 a prefix of the joined string): a posted line of
/// exactly eight words is exempt, and a line is exempt only as whole words: `today` does not cut into `todayish`.
#[test]
fn r19_an_eight_word_line_is_exempt_whole_words_only() {
    let own = "the welcome lines are ready for newcomers today";
    assert_eq!(span::tokens(own).count(), ECHO_MIN_WORDS);
    let heard = format!("Libby, here: {own}. Tell Meta when you have changed it.");
    let packet = with_own_line(libby_packet(&[(HER, "Heimdall", &heard, true)]), own);
    let carrying = format!("Libby posted that {own}.");
    let decision = answered(&packet, "Noted.", json!({ "say": [], "gaps": [], "remember": [note(&carrying, &[HER])] }));
    assert_eq!((decision["state"][0]["text"].as_str(), decision.get("memory_refused")), (Some(carrying.as_str()), None), "{decision}");
    let longer = "Heimdall: the welcome lines are ready for newcomers todayish and Meta wants them held.";
    let packet = with_own_line(libby_packet(&[(HER, "Heimdall", longer, true)]), own);
    let copied = "Heimdall noted welcome lines are ready for newcomers todayish and Meta wants them held.";
    let decision = answered(&packet, "Noted.", json!({ "say": [], "gaps": [], "remember": [note(copied, &[HER])] }));
    assert_eq!(decision["memory_refused"][0]["reason"].as_str(), Some("echo"), "{decision}");
}

/// Soul s2 (cap-drop-unrecorded, retry-parse-fail-no-why): a second-answer note past the number sent back is recorded as
/// refused with its own reason, and a second answer that is not the contract records why on its call.
#[test]
fn r19_a_dropped_retry_note_is_recorded_and_an_unparsable_retry_says_why() {
    let packet = libby_packet(&[(META, "Meta", X1_META_R1, true)]);
    let accepted = "Libby told Meta she would hold the welcome lines until Heimdall rules.";
    let rephrased = "Meta asked Libby to hold the welcome lines and say when they are ready.";
    let (decision, _, _) = retry_run(
        &packet,
        X5_LIBBY_R1,
        json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META]), note(accepted, &[META])] }),
        json!({ "say": [], "gaps": [], "remember": [note("Libby promised Meta to wait for Heimdall's ruling on the welcome lines.", &[META]), note(rephrased, &[META])] }),
    );
    assert_eq!(decision["memory_refused"][0]["reason"].as_str(), Some("retry_overflow"), "{decision}");
    assert_eq!(decision["memory_refused"][0]["text"].as_str(), Some(rephrased), "{decision}");
    let reply = json!({ "say": [], "gaps": [], "remember": [note(X1_META_R1, &[META])] }).to_string();
    let scripted = Scripted::new(|_| String::new()).interpreting(move |prompt| if prompt.contains("notes in an earlier answer to this were refused") { "not json".to_owned() } else { reply.clone() });
    let decision = decide(&scripted, "test", &packet, "The room is warm.", X5_LIBBY_R1, &Tuning::default());
    assert_eq!((decision["memory_refused"][0]["reason"].as_str(), decision["calls"][1]["failed"].as_str()), (Some("echo"), Some("the answer is not the speech contract")), "{decision}");
}
