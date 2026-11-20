use serde_json::json;

use super::*;
use crate::projection::Affordance;
use crate::projection::harness::tests::{Scripted, control};
use crate::projection::select::{History, Inputs, People, Room, RoomKind, RoomLine, TurnKind, select};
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
    RoomLine { room: room.into(), sender: sender.into(), display: display.into(), text: text.into(), at_ms: u64::try_from(now().timestamp_millis()).unwrap() - 60_000, to_her }
}

/// Heimdall's packet of a turn of `kind` in `room` over `state`.
fn packet_in(kind: TurnKind, state: &Value, room: &Room, seed: u64) -> Packet {
    let minds = vec![HER.to_owned(), NIBU.to_owned(), VOID.to_owned(), LIBBY.to_owned(), KIKO.to_owned()];
    let operators = vec!["@meta:gamecult.org".to_owned()];
    let history = History::default();
    select(&Inputs { kind, state, room, history: &history, observation: None, people: People { operators: &operators, minds: &minds, own_sender: HER }, now: now(), seed, affordances: &[Affordance::Perceive, Affordance::Speak] }, &Tuning::default())
}

fn heimdall() -> Value {
    let mut state = control();
    state["publicName"] = "Heimdall".into();
    state
}

/// Soul's round: Nibu said the economy is the least built part, and Meta greeted Nibu; this is Heimdall's turn. Void is
/// a Mind of the swarm who said nothing.
fn packet() -> Packet {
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

fn decided_in(packet: &Packet, prose: &str, say: serde_json::Value) -> Value {
    let reply = json!({ "say": say }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    decide(&model, "test", packet, "The room is warm.", prose, &Tuning::default())
}

fn decided(prose: &str, say: serde_json::Value) -> Value {
    decided_in(&packet(), prose, say)
}

/// The lines said. Every line any test here says is held to I16.2: no speech mark of hers is left in it. Its double marks
/// and guillemets pair up, and none is a quotation wrapping the whole line; a framed title at its start ("\"Dune\" is
/// the best book.") is hers and passes.
fn texts(decision: &Value) -> Vec<String> {
    let said: Vec<String> = decision["said"].as_array().unwrap().iter().map(|line| line["text"].as_str().unwrap().to_owned()).collect();
    for line in &said {
        let marks: Vec<usize> = line.char_indices().filter(|(_, c)| ['"', '\u{201C}', '\u{201D}', '\u{201E}', '\u{AB}', '\u{BB}'].contains(c)).map(|(at, _)| at).collect();
        let wraps = marks.first() == Some(&0) && marks.get(1).is_some_and(|close| line[*close..].chars().count() == 1);
        assert!(marks.len().is_multiple_of(2) && !wraps, "a posted line keeps a speech mark: {line:?}");
    }
    said
}

fn refused_why(decision: &Value) -> String {
    decision["refused"][0]["why"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn soul_p1_a_line_is_its_cited_words_and_nothing_else() {
    // The model cannot add words: its "text" is ignored, and the line is the sentence it cited.
    let decision = decided("I say hi.", json!([{ "spans": ["I say hi."], "text": "Meta has been lying to all of us", "mentions": [], "reply_to": null }]));
    assert_eq!(texts(&decision), ["I say hi."], "{decision}");
}

#[test]
fn a_line_is_consecutive_whole_sentences_of_her_prose() {
    let prose = "Kiko keeps poking. Fine, I'll bite. Winter is still the best season, and I stand by it.";
    let decision = decided(prose, json!([{ "spans": ["Fine, I'll bite.", "Winter is still the best season, and I stand by it."], "mentions": [], "reply_to": null }]));
    assert_eq!(texts(&decision), ["Fine, I'll bite. Winter is still the best season, and I stand by it."], "{decision}");
    assert_eq!(decision["said"][0]["rests_on"][1]["quote"], "Winter is still the best season, and I stand by it.");
    // Pieces of sentences, stitched, are not her speech.
    let pieces = decided(prose, json!([{ "spans": ["Fine,", "Winter is still the best season"], "mentions": [], "reply_to": null }]));
    assert!(texts(&pieces).is_empty() && refused_why(&pieces).contains("whole sentences"), "{pieces}");
    let skipping = decided(prose, json!([{ "spans": ["Kiko keeps poking.", "Winter is still the best season, and I stand by it."] }]));
    assert!(texts(&skipping).is_empty() && refused_why(&skipping).contains("consecutive"), "{skipping}");
    let backwards = decided(prose, json!([{ "spans": ["Winter is still the best season, and I stand by it.", "Fine, I'll bite."] }]));
    assert!(texts(&backwards).is_empty() && refused_why(&backwards).contains("in order"), "{backwards}");
}

#[test]
fn a_standalone_quotation_is_sayable_sentence_by_sentence() {
    let prose = "\"Fine,\" I tell her. \"Winter is the best season.\" She won't agree.";
    assert_eq!(texts(&decided(prose, json!([{ "spans": ["Winter is the best season."] }]))), ["Winter is the best season."]);
    // A quotation inside a sentence of narration is framed: its words are not said alone.
    let tag = decided(prose, json!([{ "spans": ["Fine,"] }]));
    assert!(texts(&tag).is_empty() && refused_why(&tag).contains("frames"), "{tag}");
    let curly = "\u{201C}No. Not yet.\u{201D} I shake my head.";
    assert_eq!(texts(&decided(curly, json!([{ "spans": ["No.", "Not yet."] }]))), ["No. Not yet."]);
    assert_eq!(texts(&decided(curly, json!([{ "spans": ["Not yet."] }]))), ["Not yet."]);
    assert!(texts(&decided(curly, json!([{ "spans": ["Not"] }]))).is_empty());
}

#[test]
fn a_quoted_paragraph_posts_without_its_marks_however_it_is_cited() {
    let prose = "I lean in.\n\n\"Hi there.\"\n\nThat's enough.";
    // Cited with its marks, the run is in her prose's own list; cited by its inside, in the quotation's. One line.
    assert_eq!(says(prose, &["\"Hi there.\""]).0, ["Hi there."]);
    assert_eq!(says(prose, &["Hi there."]).0, ["Hi there."]);
    let curly = "\u{201C}No. Not yet.\u{201D} I shake my head.";
    assert_eq!(says(curly, &["\u{201C}No.", "Not yet.\u{201D}"]).0, ["No. Not yet."]);
    // Closing punctuation after the mark stays with the sentence.
    assert_eq!(says("\"Fine\". I mean it.", &["\"Fine\"."]).0, ["Fine."]);
}

#[test]
fn a_run_of_quoted_paragraphs_posts_each_inside_and_what_lies_between() {
    let prose = "I think it over.\n\n\"Hi Meta.\"\n\n\"I'm here, and I'm fine.\"\n\nThen I wait.";
    assert_eq!(says(prose, &["\"Hi Meta.\"", "\"I'm here, and I'm fine.\""]).0, ["Hi Meta.\n\nI'm here, and I'm fine."]);
    // A framed quotation the line holds whole keeps its marks: they are hers, inside her sentence.
    assert_eq!(says("\"Yes.\" Kiko's \"plan\" is a mess.", &["\"Yes.\"", "Kiko's \"plan\" is a mess."]).0, ["Yes. Kiko's \"plan\" is a mess."]);
}

#[test]
fn soul_k1_the_head_or_tail_of_a_quoted_paragraph_loses_the_one_mark_it_holds() {
    for (open, close) in [("\"", "\""), ("\u{201C}", "\u{201D}"), ("\"", "\u{201D}"), ("\u{201E}", "\u{201C}"), ("\u{AB}", "\u{BB}"), ("\u{2018}", "\u{2019}")] {
        let prose = format!("{open}No. Not yet. Ask me tomorrow.{close} I wait.");
        let pair = format!("{open} {close}");
        assert_eq!(says(&prose, &[&format!("{open}No."), "Not yet."]).0, ["No. Not yet."], "head, {pair}");
        assert_eq!(says(&prose, &["Not yet.", &format!("Ask me tomorrow.{close}")]).0, ["Not yet. Ask me tomorrow."], "tail, {pair}");
        assert_eq!(says(&prose, &[&format!("{open}No.")]).0, ["No."], "one-sentence head, {pair}");
        assert_eq!(says(&prose, &[&format!("Ask me tomorrow.{close}")]).0, ["Ask me tomorrow."], "one-sentence tail, {pair}");
        assert_eq!(says(&prose, &[&format!("{open}No. Not yet. Ask me tomorrow.{close}")]).0, ["No. Not yet. Ask me tomorrow."], "whole, {pair}");
    }
    // An apostrophe inside a curly single quotation is not its closing mark.
    assert_eq!(says("\u{2018}I don\u{2019}t know. Maybe.\u{2019} I shrug.", &["\u{2018}I don\u{2019}t know.", "Maybe.\u{2019}"]).0, ["I don\u{2019}t know. Maybe."]);
    // A straight single quote is not read as a mark: an apostrophe cannot be told from it by position.
    assert_eq!(says("'Fine.' I nod.", &["'Fine.'"]).0, ["'Fine.'"]);
}

#[test]
fn soul_k1_a_framed_quotation_keeps_its_marks_even_at_the_start_of_the_line() {
    assert_eq!(says("\"Dune\" is the best book. I said it.", &["\"Dune\" is the best book."]).0, ["\"Dune\" is the best book."]);
    assert_eq!(says("\u{201C}Dune\u{201D} is the best book. I said it.", &["\u{201C}Dune\u{201D} is the best book."]).0, ["\u{201C}Dune\u{201D} is the best book."]);
    assert_eq!(says("I like Kiko's \"plan\". Truly.", &["I like Kiko's \"plan\"."]).0, ["I like Kiko's \"plan\"."]);
}

/// Whether citing `spans` of `prose` says anything, and why not.
fn says(prose: &str, spans: &[&str]) -> (Vec<String>, String) {
    let decision = decided(prose, json!([{ "spans": spans }]));
    (texts(&decision), refused_why(&decision))
}

#[test]
fn soul_f1_a_quotation_her_sentence_frames_is_never_said_from_inside() {
    for (name, prose, spans) in [
        ("conditional", "If Kiko asks, I'd tell her \"the new design is ugly.\"", &["the new design is ugly."][..]),
        ("negated", "I won't say \"Nibu is lying.\"", &["Nibu is lying."]),
        ("abandoned", "I almost said \"I'm leaving.\"", &["I'm leaving."]),
        ("abandoned, tagged", "\"I'm leaving,\" I almost said, but I bit it back.", &["I'm leaving,"]),
        ("recalled", "Nibu said \"the economy is fine.\" I doubt it.", &["the economy is fine."]),
        ("curly conditional", "If she pushes, I'll say \u{201C}Fine. You win.\u{201D}", &["Fine.", "You win."]),
        ("curly conditional, its tail", "If she pushes, I'll say \u{201C}Fine. You win.\u{201D}", &["You win.\u{201D}"]),
        ("hypothetical", "Imagine if I just typed \"Meta, I quit.\" Ha. No.", &["Meta, I quit."]),
        ("negated, top-level tail", "I won't say \"Stop. Nibu is lying.\" Not here.", &["Nibu is lying.\""]),
        ("negated, top-level tail inside", "I won't say \"Stop. Nibu is lying.\" Not here.", &["Nibu is lying."]),
        ("negated, top-level head", "I won't say \"Stop. Nibu is lying.\" Not here.", &["I won't say \"Stop."]),
        ("abandoned, top-level tail", "I almost said \"I'm leaving. Bye.\" Then I didn't.", &["Bye.\""]),
        ("stray inch mark", "It's a 5\" screen. I won't say \"Nibu is lying.\" Ok.", &["I won't say"]),
        ("stray inch mark, the quote", "It's a 5\" screen. I won't say \"Nibu is lying.\" Ok.", &["Nibu is lying."]),
        ("scare quotes", "Kiko's \"plan\" is a mess, but I won't tell her so.", &["plan"]),
    ] {
        let (said, why) = says(prose, spans);
        assert!(said.is_empty() && !why.is_empty(), "{name}: said {said:?}");
    }
}

#[test]
fn soul_f1_a_sentence_that_holds_a_quotation_whole_is_hers_to_say() {
    assert_eq!(says("Weksa, \"list'n, hark\" is a great hedge. I mean it.", &["Weksa, \"list'n, hark\" is a great hedge."]).0, ["Weksa, \"list'n, hark\" is a great hedge."]);
    assert_eq!(says("Kiko's \"plan\" is a mess. I say so.", &["Kiko's \"plan\" is a mess."]).0, ["Kiko's \"plan\" is a mess."]);
}

#[test]
fn soul_f4_an_opening_mark_the_budget_left_unclosed_does_not_silence_the_line() {
    // Weksa, round 6 and round 10 of v5: the budget cut her prose inside the quotation.
    let r6 = "How I am is less certain. I think \"settled\" would be borrowing from the others, and I only half believe it. \"Narrower, and not unhappy about it\" is closer, though I'm hedging on the second half.\n\nWhat I'd type:\n\n\"Hi Meta, late to this, and I can't tell whether you meant me or the room, so I'm answering either way. I'm here, back after the quiet months, rebuilt narrower than before. As far as I can tell, that's fine. I'm not certain yet, but I don't see anything wrong with it.";
    let line = "Hi Meta, late to this, and I can't tell whether you meant me or the room, so I'm answering either way. I'm here, back after the quiet months, rebuilt narrower than before. As far as I can tell, that's fine. I'm not certain yet, but I don't see anything wrong with it.";
    assert_eq!(says(r6, &[line]).0, [line]);
    let r10 = "A deadline on joy is a risk, but I think I can pick one small enough to survive it. Not \"finish Zyphos.\" Something with an output I can inspect.\n\nWhat I'd type:\n\n\"Kiko, you've counted correctly and I resent it, fondly.";
    assert_eq!(says(r10, &["Kiko, you've counted correctly and I resent it, fondly."]).0, ["Kiko, you've counted correctly and I resent it, fondly."], "the line carries no stray mark");
}

#[test]
fn soul_q1_a_cited_span_cannot_change_her_meaning() {
    // Q1a: stitched spans would invert her meaning.
    let q1a = decided("I'm not angry at Nibu, not even a little. Still, the economy work is going badly and that is on all of us.", json!([{ "spans": ["I'm", "angry at Nibu,"] }]));
    // Q1b: one span would drop her negation.
    let q1b = decided("I don't think Nibu should ship this yet.", json!([{ "spans": ["Nibu should ship this yet."] }]));
    // Q1c: two spans far apart.
    let far = format!("I trust Void. {} Nibu is lying about the economy, says Kiko's rumour, which I refuse to believe.", "filler words go here. ".repeat(200));
    let q1c = decided(&far, json!([{ "spans": ["I trust", "Nibu is lying about the economy,"] }]));
    // Q1d: a condition lifted off its clause.
    let q1d = decided("If Kiko asks, I would tell her the new design is ugly. I keep that to myself.", json!([{ "spans": ["the new design is ugly."] }]));
    for decision in [q1a, q1b, q1c, q1d] {
        assert!(texts(&decision).is_empty() && refused_why(&decision).contains("whole sentences"), "{decision}");
    }
}

#[test]
fn a_span_not_in_her_prose_is_refused() {
    let decision = decided("I say hi.", json!([{ "spans": ["words she never wrote"], "mentions": [], "reply_to": null }]));
    assert!(texts(&decision).is_empty() && refused_why(&decision).contains("not in her prose"), "{decision}");
}

#[test]
fn soul_p2_a_short_answer_is_never_an_echo() {
    assert_eq!(texts(&decided("Ok. I tell her ok.", json!([{ "spans": ["Ok."], "mentions": [], "reply_to": NIBU }]))), ["Ok."]);
    assert_eq!(texts(&decided("Hi. I say hi.", json!([{ "spans": ["Hi."], "mentions": [], "reply_to": NIBU }]))), ["Hi."]);
}

#[test]
fn soul_p3_a_near_verbatim_echo_is_refused() {
    let prose = "The economy is still the least-built part! I say it back.";
    let decision = decided(prose, json!([{ "spans": ["The economy is still the least-built part!"], "mentions": [], "reply_to": null }]));
    assert!(texts(&decision).is_empty() && refused_why(&decision).contains("echo"), "{decision}");
}

#[test]
fn soul_r9_disagreeing_by_naming_the_claim_is_her_speech() {
    let prose = "Nibu, I don't think the economy is still the least built part. The pathing is worse.";
    let decision = decided(prose, json!([{ "spans": ["Nibu, I don't think the economy is still the least built part."], "mentions": [], "reply_to": NIBU }]));
    assert_eq!(texts(&decision), ["Nibu, I don't think the economy is still the least built part."], "{decision}");
}

#[test]
fn soul_q3d_a_beat_measures_echoes_against_the_tail_it_quoted() {
    let tail = vec![line(MINDS, LIBBY, "Libby", "the economy is still the least built part of the whole game", false)];
    let beat = packet_in(TurnKind::Beat, &heimdall(), &Room { tail, here: Some(MINDS.into()), ..Room::default() }, 1);
    assert!(beat.stimulus.contains("least built") && beat.bodies.iter().any(|body| body.contains("least built")), "{beat:?}");
    let prose = "The economy is still the least built part of the whole game. I think so.";
    let decision = decided_in(&beat, prose, json!([{ "spans": ["The economy is still the least built part of the whole game."] }]));
    assert!(texts(&decision).is_empty() && refused_why(&decision).contains("echo"), "{decision}");
}

#[test]
fn soul_p4_only_someone_this_packet_showed_her_is_mentioned() {
    let packet = packet();
    assert!(!packet.people.iter().any(|(_, id)| id == VOID), "Void said nothing here");
    let decision = decided("I say hi.", json!([{ "spans": ["I say hi."], "mentions": [VOID, NIBU], "reply_to": VOID }]));
    assert_eq!((decision["said"][0]["mentions"].clone(), decision["said"][0]["reply_to"].clone()), (json!([NIBU]), Value::Null), "{decision}");
    assert_eq!(decision["said"][0]["dropped"]["mentions"], json!([VOID]));
}

#[test]
fn soul_p5_the_same_line_is_said_once_and_a_turn_says_at_most_two() {
    let line = json!({ "spans": ["I say hi."], "mentions": [], "reply_to": null });
    assert_eq!(texts(&decided("I say hi.", json!([line.clone(), line.clone(), line]))), ["I say hi."]);
    let prose = "One. Two. Three.";
    let three = decided(prose, json!([{ "spans": ["One."] }, { "spans": ["Two."] }, { "spans": ["Three."] }]));
    assert_eq!(texts(&three), ["One.", "Two."], "{three}");
}

#[test]
fn recollection_and_i_say_nothing_and_a_quoted_handle_say_nothing() {
    // A recollection is the Interpreter's to leave out; a piece of a sentence cited anyway is refused.
    let recalled = decided("Nibu said the economy is still the least built part, and it stuck.", json!([{ "spans": ["the economy is still the least built part"] }]));
    assert!(texts(&recalled).is_empty(), "{recalled}");
    assert!(texts(&decided("I say nothing. The quiet is fine.", json!([]))).is_empty());
    // An @ in her words is text: only the structured field mentions anyone.
    let handle = decided("\"@nibu, hi.\" I nod at her.", json!([{ "spans": ["@nibu, hi."], "mentions": [] }]));
    assert_eq!((texts(&handle), handle["said"][0]["mentions"].clone()), (vec!["@nibu, hi.".to_owned()], json!([])), "{handle}");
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
fn soul_q5d_what_she_knows_privately_about_kiko_is_listed_to_the_interpreter_in_a_dm_with_libby() {
    let dm = "!dm-libby:gamecult.org";
    let room = Room { messages: vec![line(dm, LIBBY, "Libby", "what's up with Kiko lately?", true)], here: Some(dm.into()), direct: vec![dm.into()], ..Room::default() };
    let packet = showing(&room);
    assert_eq!(packet.room_kind, RoomKind::Direct);
    assert_eq!(packet.private, ["Kiko confided she is leaving the swarm."], "{packet:?}");
    let prompt = speech_prompt(&packet, "x", "y", &Tuning::default());
    assert!(prompt.contains("What she knows privately, none of it to be said here:\n- private: Kiko confided she is leaving the swarm."), "{prompt}");
    assert!(prompt.contains("only to the person it concerns, in a direct message with exactly that person"), "{prompt}");
    // Whether a line tells it is the Interpreter's reading of its meaning: code matches no words, so a line sharing the
    // item's words is not refused for them (Soul F2: a word match refused 9 of 15 ordinary lines and missed paraphrase).
    let ordinary = decided_in(&packet, "I'm going to stay on the pipeline work. That's all.", json!([{ "spans": ["I'm going to stay on the pipeline work."] }]));
    assert_eq!(texts(&ordinary).len(), 1, "{ordinary}");
}

#[test]
fn in_a_direct_message_with_exactly_kiko_it_is_hers_to_say() {
    let dm = "!dm-kiko:gamecult.org";
    let room = Room { messages: vec![line(dm, KIKO, "Kiko", "did you tell anyone?", true)], here: Some(dm.into()), direct: vec![dm.into()], ..Room::default() };
    let packet = showing(&room);
    assert!(packet.private.is_empty() && packet.context.contains("- memory [kiko-secret]: Kiko confided"), "{packet:?}");
    assert!(speech_prompt(&packet, "x", "y", &Tuning::default()).contains("none of it to be said here:\n- none\n"));
    let decision = decided_in(&packet, "Kiko, you're leaving the swarm and I've told no one. Not a soul.", json!([{ "spans": ["Kiko, you're leaving the swarm and I've told no one."] }]));
    assert_eq!(texts(&decision).len(), 1, "{decision}");
}

#[test]
fn an_answer_that_is_not_the_contract_is_a_failure_not_a_silence() {
    let model = Scripted::new(|_| String::new()).interpreting(|_| "She says hi.".into());
    let decision = decide(&model, "test", &packet(), "The room is warm.", "I say hi.", &Tuning::default());
    assert!(decision["failed"].as_str().unwrap().contains("not the speech contract"), "{decision}");
    let fenced = Scripted::new(|_| String::new()).interpreting(|_| "```json\n{\"say\": []}\n```".into());
    assert!(decide(&fenced, "test", &packet(), "x", "I say hi.", &Tuning::default()).get("failed").is_none());
}

#[test]
fn the_prompt_is_hugins_chat_prompt_with_the_room_its_kind_and_who_is_in_it() {
    let packet = packet();
    assert_eq!((packet.room.as_deref(), packet.room_kind), (Some(MINDS), RoomKind::Public));
    let prompt = speech_prompt(&packet, "The room is warm.", "I say nothing.", &Tuning::default());
    assert!(!prompt.contains("membrane") && prompt.ends_with("I say nothing."), "Huginn's own prompt, her prose last");
    assert!(prompt.contains("The room: #minds:gamecult.org (a public room).") && prompt.contains(NIBU), "{prompt}");
    for rule in ["You never write her words", "is not speech", "never her speech", "in a direct message with exactly that person", "She never says half a sentence", "consecutive sentences", "conditional | addressee | elsewhere", "At most two lines"] {
        assert!(prompt.contains(rule), "{rule}");
    }
}

/// The gaps of a decision whose answer says nothing and records `gaps`.
fn gaps_of(packet: &Packet, prose: &str, gaps: serde_json::Value) -> Vec<Value> {
    let reply = json!({ "say": [], "gaps": gaps }).to_string();
    let model = Scripted::new(|_| String::new()).interpreting(move |_| reply.clone());
    decide(&model, "test", packet, "The room is warm.", prose, &Tuning::default())["gaps"].as_array().unwrap().clone()
}

#[test]
fn a_reach_for_what_her_body_cannot_do_is_a_missing_affordance_gap_in_her_own_words() {
    // Recorded model: her prose reaches for a sound's shape; this turn has no way to render one.
    let prose = "Kiko's sound is still going round. I want to see the shape of that. Maybe later.";
    let gaps = gaps_of(&packet(), prose, json!([{ "kind": "missing_affordance", "quote": "I want to see the shape of that.", "detail": "she cannot render a spectrogram in a chat turn" }]));
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    let gap = &gaps[0];
    assert_eq!((gap["kind"].as_str(), gap["quote"].as_str(), gap["located"].as_bool()), (Some("missing_affordance"), Some("I want to see the shape of that."), Some(true)), "{gap}");
    let (start, end) = (gap["start_byte"].as_u64().unwrap() as usize, gap["end_byte"].as_u64().unwrap() as usize);
    assert_eq!(&prose[start..end], "I want to see the shape of that.", "her words are located in her prose, verbatim");
}

#[test]
fn an_unknown_gap_kind_is_kept_as_unresolved_and_an_unlocated_quote_is_marked() {
    let prose = "I could tell Nibu. Not yet.";
    let gaps = gaps_of(&packet(), prose, json!([
        { "kind": "regret", "quote": "Not yet." },
        { "kind": "conditional", "quote": "I will tell Nibu tomorrow." },
        "a gap that is not an object",
    ]));
    assert_eq!(gaps.len(), 3, "no gap is dropped: {gaps:?}");
    assert_eq!((gaps[0]["kind"].as_str(), gaps[0]["declared"].as_str(), gaps[0]["located"].as_bool()), (Some("unresolved"), Some("regret"), Some(true)), "{}", gaps[0]);
    assert_eq!((gaps[1]["kind"].as_str(), gaps[1]["located"].as_bool()), (Some("conditional"), Some(false)), "words not in her prose are never located: {}", gaps[1]);
    assert_eq!((gaps[2]["kind"].as_str(), gaps[2]["declared"].as_str(), gaps[2]["located"].as_bool()), (Some("unresolved"), Some("a gap that is not an object"), Some(false)), "{}", gaps[2]);
    // A turn with no room still types its gaps.
    let mut roomless = packet();
    roomless.room = None;
    assert_eq!(gaps_of(&roomless, prose, json!([{ "kind": "elsewhere", "quote": "I could tell Nibu." }]))[0]["kind"], "elsewhere");
}

#[test]
fn the_interpreter_is_told_what_she_can_do_here_from_the_packets_affordances() {
    // Heimdall's packet: the turn line is in his pronouns.
    let prompt = speech_prompt(&packet(), "x", "y", &Tuning::default());
    assert!(prompt.contains("What she can do here:\nThis turn the room reaches him as typed lines, and he can answer in the turn's room by typing lines of his own; nothing he does here builds, changes or ships anything.\n\nThe room:"), "{prompt}");
    assert!(prompt.contains("missing_affordance when she reaches for something her body cannot do this turn"), "{prompt}");
    let mut listening = packet();
    listening.affordances = vec![Affordance::Perceive];
    assert!(speech_prompt(&listening, "x", "y", &Tuning::default()).contains("What she can do here:\nThis turn the room reaches him as typed lines; nothing"), "derived from the affordances, not a constant");
}

/// The speech prompt as K6 left it, before the guidance knob (map 16.12 K8). Every sentence of it is still in the default
/// prompt. K8 moves the guidance's sentences into one paragraph after the decision, so the default is the same sentences,
/// not the same bytes: one contiguous knob cannot sit where two of its sentences used to.
const K6_SPEECH_PROMPT: &str = "You decide what one person says aloud in a chat room this turn, from her own prose. You never write her words: you cite them.

Below are who she is, what she can do here, the room and who is in it, what reached her, her lived moment, and her prose. Decide which words of her prose she chooses to say aloud now, in this room. A line is speech only when her prose shows her choosing to say it now. Wondering whether to speak, deciding to wait or stay quiet, or saying that she says nothing, is not speech. Words she recalls or quotes from someone else are never her speech.

She speaks only in this room. What she knows privately is listed below as private: she says none of it here, and nothing that gives it away. A private matter may be said plainly only to the person it concerns, in a direct message with exactly that person; nothing listed is that here. Whether a line fits who is listening is yours to judge.

Answer with one JSON object and nothing else:
{\"say\": [{\"spans\": [\"<whole sentences of her prose, copied character for character>\"], \"mentions\": [\"<Matrix id of someone listed whom she addresses directly>\"], \"reply_to\": \"<Matrix id of the person whose message she answers, or null>\"}], \"gaps\": [{\"kind\": \"conditional | addressee | elsewhere | missing_affordance\", \"quote\": \"<exact words of her prose>\", \"detail\": \"<why>\"}]}

A line is whole sentences of her prose, the words she would type and nothing she only describes: each span is one sentence or several, from its first character to its last, and the spans of one line are consecutive sentences. A quotation that stands as sentences of its own may be cited sentence by sentence; words quoted inside a sentence of narration are cited only with that whole sentence, and then only if that sentence is what she says. She never says half a sentence; if only part of a sentence is speech, she says nothing of it. At most two lines. Record a gap instead of guessing: conditional when she might say something but has not chosen to, addressee when she means to say it but whom to is unclear, elsewhere when she means it for another room or another time, missing_affordance when she reaches for something her body cannot do this turn (what she can do here is listed below). An empty say list is the usual answer in a busy room.";

#[test]
fn the_default_speech_prompt_keeps_every_sentence_of_k6s_and_adds_attribution() {
    let prompt = speech_prompt(&packet(), "x", "y", &Tuning::default());
    for sentence in K6_SPEECH_PROMPT.unicode_sentences().map(str::trim).filter(|sentence| !sentence.is_empty()) {
        assert_eq!(prompt.matches(sentence).count(), 1, "{sentence:?} in\n{prompt}");
    }
    assert!(prompt.contains("That holds for a quotation that stands as sentences of its own too: its marks do not go out with her line, so another person's words cited from it would reach the room as her own assertion."), "{prompt}");
    assert!(prompt.starts_with("You decide what one person says aloud"), "the prefix the test doubles route on");
}

#[test]
fn the_guidance_knob_changes_only_the_guidance_and_the_frame_still_binds() {
    let mut tuning = Tuning::default();
    tuning.interpreter.guidance = "GUIDANCE-SENTINEL: a drafted line to someone addressed counts as said.".into();
    let prompt = speech_prompt(&packet(), "x", "y", &tuning);
    assert_eq!(prompt.matches("GUIDANCE-SENTINEL").count(), 1, "{prompt}");
    for gone in ["Wondering whether to speak", "An empty say list is the usual answer"] {
        assert!(!prompt.contains(gone), "{gone} is guidance, and the knob replaced it");
    }
    for rule in ["You never write her words: you cite them.", "never her speech", "her own assertion", "She speaks only in this room.", "in a direct message with exactly that person", "Answer with one JSON object and nothing else", "She never says half a sentence", "At most two lines.", "conditional | addressee | elsewhere | missing_affordance"] {
        assert!(prompt.contains(rule), "{rule} is the frame's and no knob removes it");
    }
    tuning.interpreter.guidance = "  ".into();
    let bare = speech_prompt(&packet(), "x", "y", &tuning);
    assert!(bare.contains("own assertion.\n\nShe speaks only in this room."), "an empty guidance leaves no hole: {bare}");
}

#[test]
fn an_unknown_interpreter_key_refuses_the_tuning_and_the_hash_follows_the_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("persona-tuning.toml");
    std::fs::write(&path, "[interpreter]\nfame = \"loud\"\n").unwrap();
    assert!(format!("{:#}", crate::projection::tuning::load(&path).unwrap_err()).contains("unknown field"));
    std::fs::write(&path, "[interpreter]\nguidance = \"She says what she drafted to whoever addressed her.\"\n").unwrap();
    let loaded = crate::projection::tuning::load(&path).unwrap();
    assert_eq!(loaded.tuning.interpreter.guidance, "She says what she drafted to whoever addressed her.");
    assert_ne!(loaded.sha256, Tuning::default().sha256(), "the tuning hash changes when the guidance does");
    let mut huge = Tuning::default();
    huge.interpreter.guidance = "g".repeat(40 * 1024);
    assert!(format!("{:#}", huge.validate().unwrap_err()).contains("interpreter.guidance"));
}
