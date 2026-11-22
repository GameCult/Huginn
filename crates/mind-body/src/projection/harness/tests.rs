use std::cell::RefCell;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use super::*;
use crate::address::is_for;
use crate::projection::interpret::SPEECH_OPENING;
use crate::projection::narrate::{Answer, Failed, PROJECTOR_OPENING, Spent};

const HER: &str = "@eureka:gamecult.org";

pub(crate) fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/harness")
}

pub(crate) fn control() -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("states/control.json")).unwrap()).unwrap()
}

fn room(name: &str) -> Fixture {
    Fixture::load(&fixtures().join("rooms").join(name)).unwrap()
}

/// A recorded model: the Projector narrates a fixed line; the Persona stage answers by `persona(prompt)`; the
/// Interpreter by `interpreter(prompt)`, by default `drafted_lines`. Every call is kept, with its usage counted.
pub(crate) struct Scripted {
    pub calls: RefCell<Vec<(String, String)>>,
    pub persona: Box<dyn Fn(&str) -> String>,
    pub interpreter: Box<dyn Fn(&str) -> String>,
}

impl Scripted {
    pub(crate) fn new(persona: impl Fn(&str) -> String + 'static) -> Self {
        Self { calls: RefCell::default(), persona: Box::new(persona), interpreter: Box::new(drafted_lines) }
    }

    pub(crate) fn interpreting(mut self, interpreter: impl Fn(&str) -> String + 'static) -> Self {
        self.interpreter = Box::new(interpreter);
        self
    }
}

/// The recorded Interpreter of the tests: every draft the prompt numbers is sent, mentioning no one. A test double, not
/// the speech rule: whether she means a draft now is the live Interpreter's judgement.
pub(crate) fn drafted_lines(prompt: &str) -> String {
    let numbered = prompt.rsplit("drafts, by number:\n").next().unwrap_or_default();
    let say: Vec<Value> = (1..).take_while(|n| numbered.lines().any(|line| line.starts_with(&format!("{n}. ")))).map(|n| json!({ "draft": n, "mentions": [], "in_reply_to": null })).collect();
    // Every line the prompt marks said to her asks her to hold nothing (K59), and every line is clear of every hold listed
    // (K60).
    let no_hold: Vec<&str> = prompt.lines().filter_map(|line| line.strip_prefix("- ")?.split_once(" (said to ")).map(|(id, _)| id).filter(|id| !id.contains(' ')).collect();
    let holds = prompt.split("\nHolds:\n").nth(1).unwrap_or_default();
    let clear_of: Vec<&str> = holds.lines().take_while(|line| !line.is_empty()).filter_map(|line| line.strip_prefix("- ")?.split_once(" \u{2014} ")).map(|(id, _)| id).collect();
    let say: Vec<Value> = say.into_iter().map(|mut line| {
        line["clear_of"] = json!(clear_of);
        line
    }).collect();
    json!({ "say": say, "gaps": [], "no_hold": no_hold }).to_string()
}

impl Model for Scripted {
    fn ask(&self, _request_id: &str, model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        self.calls.borrow_mut().push((model.to_owned(), prompt.to_owned()));
        let text = if prompt.starts_with(SPEECH_OPENING) {
            (self.interpreter)(prompt)
        } else if prompt.starts_with(PROJECTOR_OPENING) {
            "The room is slow and so is he.".to_owned()
        } else {
            (self.persona)(prompt)
        };
        Ok(Answer { text, usage: Some(Spent { model: model.to_owned(), input_tokens: 10, output_tokens: 2, cache_read_tokens: 1, cache_write_tokens: 0, reasoning_tokens: None }) })
    }
}

/// The connector's replay store over `inner` (ModelConnector's contract): an id binds the first prompt it carried; that
/// prompt again is answered with the first answer, any other is refused `ReplayConflict`, as the kit refuses it. Every
/// id asked is kept in order.
pub(crate) struct Replaying<'a> {
    pub inner: &'a dyn Model,
    pub ids: RefCell<Vec<String>>,
    bound: RefCell<std::collections::BTreeMap<String, (String, Answer)>>,
}

impl<'a> Replaying<'a> {
    pub(crate) fn over(inner: &'a dyn Model) -> Self {
        Self { inner, ids: RefCell::default(), bound: RefCell::default() }
    }
}

impl Model for Replaying<'_> {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        self.ids.borrow_mut().push(request_id.to_owned());
        if let Some((sent, answer)) = self.bound.borrow().get(request_id) {
            return if sent == prompt { Ok(answer.clone()) } else { Err(Failed { reason: "the connector refused the call: ReplayConflict".into(), usage: None }) };
        }
        let answer = self.inner.ask(request_id, model, prompt, schema)?;
        self.bound.borrow_mut().insert(request_id.to_owned(), (prompt.to_owned(), answer.clone()));
        Ok(answer)
    }
}

/// Fails the test if her stored state is asked for.
pub(crate) struct NeverAsked;

impl PersonaSource for NeverAsked {
    fn persona(&self) -> Result<(Value, String)> {
        panic!("the stored state was read")
    }
}

fn harness<'a>(dir: &Path, persona: Option<&'a dyn PersonaSource>, model: Option<&'a dyn Model>) -> Harness<'a> {
    Harness { instance: "eureka".into(), persona, model, tuning: dir.join("persona-tuning.toml") }
}

#[test]
fn a_room_fixture_parses_into_the_mouths_pending_read() {
    let fixture = room("operator-warm.toml");
    assert_eq!((fixture.her.as_str(), fixture.kind, fixture.here.as_deref()), (HER, TurnKind::Chat, Some("!dm-meta:gamecult.org")));
    let pending = MouthReader::pending(&fixture).unwrap();
    assert_eq!(pending.deliveries.len(), 1, "only the new message is delivered");
    let dm = &pending.deliveries[0];
    assert_eq!((dm.sender.as_str(), dm.sender_display.as_str(), dm.is_direct, dm.basis), ("@meta:gamecult.org", "Meta", true, Some(Basis::Direct)));
    assert!(dm.text.contains("\"busy\""), "a quoted body survives TOML: {}", dm.text);
    assert_eq!(dm.at_unix_ms, unix_ms(fixture.now - Duration::minutes(1)));
    assert_eq!(pending.tail.unwrap().len(), 2, "the tail holds every line, delivered or not");
    assert_eq!(fixture.last_heard, vec![("@meta:gamecult.org".to_owned(), unix_ms(fixture.now - Duration::days(2)))]);
}

#[test]
fn is_for_decides_whether_a_fixture_message_is_for_her() {
    let her = Addressee::new(HER, ["eureka"]);
    let for_her = |fixture: &Fixture| MouthReader::pending(fixture).unwrap().deliveries.iter().map(|delivery| is_for(&her, delivery)).collect::<Vec<_>>();
    // Kiko's reply tags her and answers her own line.
    let teased = room("mind-teases.toml");
    let delivery = &MouthReader::pending(&teased).unwrap().deliveries[0];
    assert_eq!((delivery.basis, delivery.mentions.as_slice()), (Some(Basis::Tag), [HER.to_owned()].as_slice()));
    assert_eq!(for_her(&teased), vec![true]);
    // Deru's aside is not.
    assert_eq!(for_her(&room("deru-passing.toml")), vec![false]);
    // A name in the text is, a reply to her line is, and an aside is not.
    let fixture = Fixture::parse(
        r##"
her = "@eureka:gamecult.org"
kind = "chat"
now = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
[[message]]
from = "@eureka:gamecult.org"
room = "#minds:gamecult.org"
ago = "1h"
says = "mine"
[[message]]
from = "@deru:gamecult.org"
room = "#minds:gamecult.org"
new = true
says = "Eureka, tea?"
[[message]]
from = "@deru:gamecult.org"
room = "#minds:gamecult.org"
new = true
reply_to = 1
says = "agreed"
[[message]]
from = "@deru:gamecult.org"
room = "#minds:gamecult.org"
new = true
says = "the kettle again"
"##,
    )
    .unwrap();
    assert_eq!(for_her(&fixture), vec![true, true, false]);
}

/// A reply records its relation (map 16.20.8 (D)): the delivery and the tail line both quote the line it replies to, with its
/// event, its sender and its words, as a Matrix client shows the original above the reply; a line that replies to nothing quotes
/// nothing.
#[test]
fn the_room_shows_the_line_a_reply_answers_above_it() {
    let fixture = Fixture::parse(
        r##"
her = "@eureka:gamecult.org"
kind = "chat"
now = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
[[message]]
from = "@meta:gamecult.org"
room = "#minds:gamecult.org"
ago = "1h"
says = "Back at six, tell Kiko the render can wait."
[[message]]
from = "@heimdall:gamecult.org"
room = "#minds:gamecult.org"
new = true
reply_to = 1
says = "This is what she said before she left."
"##,
    )
    .unwrap();
    let pending = MouthReader::pending(&fixture).unwrap();
    let quote = ReplyTo { event_id: "$fixture-0".into(), sender: "@meta:gamecult.org".into(), excerpt: Some("Back at six, tell Kiko the render can wait.".into()), at_cap: false };
    assert_eq!(pending.deliveries[0].reply_to, ReplyLink::Quote(quote.clone()));
    let tail = pending.tail.unwrap();
    assert_eq!((&tail[0].reply_to, &tail[1].reply_to), (&ReplyLink::Absent, &ReplyLink::Quote(quote)));
}

/// The fixture quotes as the mouth does: a line past the cap is cut at it, and the quote says it reached the cap.
#[test]
fn a_reply_to_a_line_past_the_cap_quotes_it_cut_and_says_so() {
    let long = "word ".repeat(60);
    let fixture = Fixture::parse(&format!(
        "her = \"@eureka:gamecult.org\"\nkind = \"chat\"\nnow = \"2026-11-20T15:00:00Z\"\nrooms = [\"#minds:gamecult.org\"]\n[[message]]\nfrom = \"@eureka:gamecult.org\"\nroom = \"#minds:gamecult.org\"\nago = \"1h\"\nsays = \"{long}\"\n[[message]]\nfrom = \"@kiko:gamecult.org\"\nroom = \"#minds:gamecult.org\"\nnew = true\nreply_to = 1\nsays = \"did it go out?\"\n"
    ))
    .unwrap();
    let pending = MouthReader::pending(&fixture).unwrap();
    let quote = pending.deliveries[0].reply_to.quote().unwrap();
    assert_eq!((quote.excerpt.as_ref().map(|words| words.chars().count()), quote.at_cap), (Some(REPLY_EXCERPT_CHARS), true));
}

#[test]
fn a_fixture_that_is_not_a_room_is_refused_naming_what_is_wrong() {
    let head = "her = \"@eureka:gamecult.org\"\nkind = \"chat\"\nnow = \"2026-11-20T15:00:00Z\"\nrooms = [\"#a:x\"]\n";
    for (tail, names) in [
        ("[[message]]\nfrom = \"@d:x\"\nroom = \"#b:x\"\nsays = \"hi\"\n", "not one of the rooms"),
        ("[[message]]\nfrom = \"@d:x\"\nroom = \"#a:x\"\nreply_to = 1\nsays = \"hi\"\n", "not an earlier one"),
        ("[[message]]\nfrom = \"@d:x\"\nroom = \"#a:x\"\nround = 2\nsays = \"hi\"\n", "round"),
        ("[[message]]\nfrom = \"@d:x\"\nroom = \"#a:x\"\nago = \"soon\"\nsays = \"hi\"\n", "90s"),
        ("[[message]]\nfrom = \"deru\"\nroom = \"#a:x\"\nsays = \"hi\"\n", "Matrix id"),
        ("mood = \"sunny\"\n", "unknown field"),
    ] {
        let fault = format!("{:#}", Fixture::parse(&format!("{head}{tail}")).unwrap_err());
        assert!(fault.contains(names), "{tail}: {fault}");
    }
}

#[test]
fn through_the_interpreter_her_prose_continues_the_narration_and_the_interpreter_decides_what_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let model = Scripted::new(|_| "He smiles at the screen, then types. <typed>Missed you too, friend.</typed> He does not mention the kettle.".into());
    let fixture = room("operator-warm.toml");
    let harness = harness(dir.path(), Some(&NeverAsked), Some(&model));
    let organs = Organs { persona: harness.persona, chat: Some(&fixture), addressing: fixture.addressee(), model: harness.model, domain: None, reads: None };
    let report = project(&organs, &fixture_request(&harness, &fixture, Some(control()), 3, Some(1), Through::Interpreter), fixture.now).unwrap();
    let render = &report["renders"][0];
    assert_eq!(render["interpreter"]["said"][0]["text"], "Missed you too, friend.", "{render}");
    assert_eq!(render["interpreter"]["said"][0]["room"], "!dm-meta:gamecult.org");
    assert_eq!(report["interpreter_model"], "claude-sonnet-5-5");
    assert_eq!(render["persona"]["words"], 17);
    assert_eq!((render["usage"]["input_tokens"].as_u64(), render["persona"]["usage"]["model"].as_str()), (Some(10), Some("claude-sonnet-5-5")));
    assert_eq!(report["persona_model"], "claude-sonnet-5-5");
    let calls = model.calls.borrow();
    assert_eq!(calls.len(), 3, "one Projector call, one Persona call, one Interpreter call");
    let persona_prompt = &calls[1].1;
    assert!(persona_prompt.starts_with("Everything below is prose from inside one person's life."), "Ghostlight's Persona membrane");
    assert!(persona_prompt.contains("The room is slow and so is he.") && persona_prompt.contains("hey you. I missed talking to you this week"), "the narration, then what she heard verbatim: {persona_prompt}");
    assert!(persona_prompt.contains("Use at most 180 words"), "the map's Persona budget");
    for field in ["socialBonds", "currentActivation", "bond-operator", "trust\":"] {
        assert!(!persona_prompt.contains(field), "no field name reaches the Persona: {field}");
    }
}

#[test]
fn prose_over_budget_is_cut_and_silence_says_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let long = format!("{} <typed>late words</typed>", "word ".repeat(200));
    let model = Scripted::new(move |_| long.clone());
    let fixture = room("deru-passing.toml");
    let harness = harness(dir.path(), None, Some(&model));
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: None, model: harness.model, domain: None, reads: None };
    let report = project(&organs, &fixture_request(&harness, &fixture, Some(control()), 1, Some(1), Through::Interpreter), fixture.now).unwrap();
    let persona = &report["renders"][0]["persona"];
    assert_eq!((persona["words"].as_u64(), persona["cut_at_budget"].as_bool()), (Some(180), Some(true)));
    assert_eq!(report["renders"][0]["interpreter"]["said"], json!([]), "words past the budget are not her prose, so nothing rests on them");
}

#[test]
fn a_batch_runs_every_state_by_scenario_by_sample_into_one_report() {
    let dir = tempfile::tempdir().unwrap();
    let plan = dir.path().join("plan.toml");
    let rooms = fixtures().join("rooms");
    std::fs::write(
        &plan,
        format!(
            "samples = 2\nseed = 7\nthrough = \"interpreter\"\n[[state]]\nname = \"control\"\nfile = {:?}\n[[scenario]]\nname = \"quiet\"\nroom = {:?}\n[[scenario]]\nname = \"teased\"\nroom = {:?}\n",
            fixtures().join("states/control.json").display().to_string(),
            rooms.join("quiet-beat.toml").display().to_string(),
            rooms.join("mind-teases.toml").display().to_string()
        ),
    )
    .unwrap();
    // Kiko teasing him on a chat turn draws a line; a beat's room lines, which reach his Persona too (K13), do not. The
    // speech form names the room on both (K62), so it is no beat's mark.
    let model = Scripted::new(|prompt| if prompt.contains("Kiko") && !prompt.replace("#minds:gamecult.org, whole", "").contains("#minds:gamecult.org, ") { "<typed>Winter, still.</typed> He grins.".into() } else { "He lets the hour pass.".into() });
    let report = batch(&harness(dir.path(), Some(&NeverAsked), Some(&model)), &plan).unwrap();
    for heading in ["# Persona seed batch", "## Summary", "## control × quiet, sample 1 (seed 7)", "## control × quiet, sample 2 (seed 8)", "## control × teased, sample 2 (seed 8)", "## Total usage"] {
        assert!(report.contains(heading), "{heading}\n{report}");
    }
    assert!(report.contains("| control | teased | 2/2 |") && report.contains("| control | quiet | 0/2 |"), "{report}");
    assert!(report.contains("- in #minds:gamecult.org: Winter, still.") && report.contains("  - draft 1") && report.contains("**Interpreter: nothing said.**"), "{report}");
    assert!(report.contains("| claude-sonnet-5-5 | 12 | 120 | 24 |"), "twelve calls, three a case, in the footer: {report}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "the batch wrote nothing; the caller writes the report");
}

#[test]
fn a_batch_state_without_a_file_is_her_stored_state() {
    struct Stored;
    impl PersonaSource for Stored {
        fn persona(&self) -> Result<(Value, String)> {
            Ok((control(), "mind-commit-x".into()))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let plan = dir.path().join("plan.toml");
    std::fs::write(&plan, format!("[[state]]\nname = \"stored\"\n[[scenario]]\nname = \"quiet\"\nroom = {:?}\n", fixtures().join("rooms/quiet-beat.toml").display().to_string())).unwrap();
    let model = Scripted::new(|_| String::new());
    let report = batch(&harness(dir.path(), Some(&Stored), Some(&model)), &plan).unwrap();
    assert!(report.contains("## stored × quiet, sample 1") && !report.contains("failed"), "{report}");
}

fn group_line_of(dir: &Path, name: &str) -> Option<String> {
    let fixture = room(name);
    let harness = harness(dir, None, None);
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: None, domain: None, reads: None };
    let report = project(&organs, &fixture_request(&harness, &fixture, Some(control()), 1, None, Through::Projector), fixture.now).unwrap();
    let room = report["packet"]["context"].as_str().unwrap().lines().find(|line| line.starts_with("- the conversation")).map(str::to_owned);
    let speaking = report["packet"]["speaking"].as_str().filter(|speaking| !speaking.is_empty()).map(str::to_owned);
    // The room line the Projector reads, then the speech cues the Persona and the Interpreter read (map 16.20.2).
    (room.is_some() || speaking.is_some()).then(|| format!("{} | {}", room.as_deref().unwrap_or("(none)"), speaking.as_deref().unwrap_or("(none)")))
}

#[test]
fn the_group_state_reads_each_scenario_room_as_the_golden_file_says() {
    let dir = tempfile::tempdir().unwrap();
    let mut rendered = String::new();
    for name in ["quiet-beat.toml", "operator-warm.toml", "mind-teases.toml", "deru-passing.toml"] {
        let line = group_line_of(dir.path(), name).unwrap_or_else(|| "(none)".into());
        assert!(line.split(" | ").all(|part| part.len() <= 360), "each part holds its byte budget: {line}");
        rendered.push_str(&format!("{name}: {line}
"));
    }
    let golden = include_str!("../../../fixtures/harness/golden-group.txt").replace("
", "
");
    assert_eq!(rendered, golden, "the group state moved; if deliberately, the new golden file is:
{rendered}");
}

#[test]
fn the_group_state_is_off_when_the_tuning_says_so() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("persona-tuning.toml"), "[select]
group_state = false
").unwrap();
    assert!(group_line_of(dir.path(), "mind-teases.toml").is_none());
}

/// Round 1 of a crowded room: the operator asks everyone, and `answered` Minds have answered before this one's turn.
fn chorus(answered: usize) -> Fixture {
    let minds = ["@weksa:gamecult.org", "@heimdall:gamecult.org", "@kiko:gamecult.org", "@libby:gamecult.org", "@void:gamecult.org", "@nibu:gamecult.org", "@aqua:gamecult.org"];
    let mut text = String::from("her = \"@eureka:gamecult.org\"\nkind = \"chat\"\nnow = \"2026-11-20T15:05:00Z\"\nrooms = [\"#minds:gamecult.org\"]\nhere = \"#minds:gamecult.org\"\noperators = [\"@meta:gamecult.org\"]\nminds = [\"@eureka:gamecult.org\", \"@weksa:gamecult.org\", \"@heimdall:gamecult.org\", \"@kiko:gamecult.org\", \"@libby:gamecult.org\", \"@void:gamecult.org\", \"@nibu:gamecult.org\", \"@aqua:gamecult.org\"]\n");
    text.push_str("[[message]]\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\nago = \"5m\"\nnew = true\nsays = \"afternoon, all of you. no tasks today. how's everyone doing?\"\n");
    for (at, mind) in minds.iter().take(answered).enumerate() {
        text.push_str(&format!("[[message]]\nfrom = \"{mind}\"\nname = \"{}\"\nroom = \"#minds:gamecult.org\"\nago = \"{}s\"\nnew = true\nsays = \"afternoon, Meta. doing well, thanks.\"\n", crate::address::localpart(mind), 240 - at * 20));
    }
    Fixture::parse(&text).unwrap()
}

#[test]
fn the_third_to_eighth_responder_sees_a_covered_question_and_no_duty() {
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(dir.path(), None, None);
    let mut rendered = String::new();
    for answered in 2..=7 {
        let fixture = chorus(answered);
        let organs = Organs { persona: None, chat: Some(&fixture), addressing: None, model: None, domain: None, reads: None };
        let report = project(&organs, &fixture_request(&harness, &fixture, Some(control()), 1, None, Through::Projector), fixture.now).unwrap();
        let context = report["packet"]["context"].as_str().unwrap().to_owned();
        let line = report["packet"]["speaking"].as_str().unwrap_or_default().to_owned();
        assert!(line.contains("asked the room a question, and") && line.contains("answered it"), "{line}");
        assert!(!context.contains("asked the room"), "a speech cue is never the Projector's (I16.12): {context}");
        for duty in ["owe", "haven't", "have not", "open", "still", "waiting on her", "to her", "unanswered"] {
            assert!(!line.contains(duty), "responder {}: {duty} in {line}", answered + 1);
        }
        rendered.push_str(&format!("responder {}: {line}\n", answered + 1));
    }
    let golden = include_str!("../../../fixtures/harness/golden-chorus.txt").replace("\r\n", "\n");
    assert_eq!(rendered, golden, "the chorus's group state moved; if deliberately, the new golden file is:\n{rendered}");
}

#[test]
fn soul_k9_each_outcome_fixture_opens_the_packet_with_his_words_verbatim() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = room("operator-warm.toml");
    for (file, told) in [
        ("posted.json", "- !dm-meta:gamecult.org has, from him: \"Missed you too. I'll send the render tonight.\"."),
        ("refused.json", "- Nothing reached !dm-meta:gamecult.org. What he wrote was mostly the words he had just been sent, so none of it was sent."),
        ("missing-affordance.json", "it will not happen by itself. In his thought: \"I want to show her the render, not describe it.\"."),
    ] {
        let record: Value = serde_json::from_str(&std::fs::read_to_string(fixtures().join("outcomes").join(file)).unwrap()).unwrap();
        let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: None, domain: None, reads: None };
        let request = Request { last_outcome: Some(record), ..fixture_request(&harness(dir.path(), None, None), &fixture, Some(control()), 1, None, Through::Projector) };
        let report = project(&organs, &request, fixture.now).unwrap();
        // His view opens with what came of it, his words verbatim (map 16.29.10); the Projector's packet, with the events.
        let view = report["packet"]["in_view"].as_str().unwrap();
        let first = view.split("\n\n").next().unwrap();
        assert!(first.starts_with("What came of his last turn:\n") && first.contains(told), "{file}: {view}");
        let context = report["packet"]["context"].as_str().unwrap();
        assert!(context.starts_with("What came of his last turn:\n- ") && !context.split("\nHere and now:\n").next().unwrap().contains('"'), "{file}: {context}");
        assert_eq!(report["last_outcome"]["omitted"], json!([]), "{file}");
    }
}

/// A room fixture's `[domain]` is what a read of her domain returned: `project` renders it with no forge and no mind, and
/// reports what it skipped. Without one, no section, and the report says why.
#[test]
fn k23_a_room_fixtures_domain_renders_without_the_forge() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!(
        "{}\n[[domain.repos]]\nrepo = \"GameCult/Lodur\"\n[[domain.repos.pulls]]\ntitle = \"Reflex: the knee bends first\"\nopener = \"nibu\"\nmerged_at = \"2026-11-19T12:00:00Z\"\n[[domain.skipped]]\nrepo = \"GameCult/Aetheria-legacy\"\nwhy = \"archived\"\n",
        std::fs::read_to_string(fixtures().join("rooms/quiet-beat.toml")).unwrap()
    );
    let fixture = Fixture::parse(&text).unwrap();
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: None, domain: fixture.domain(), reads: None };
    let report = project(&organs, &fixture_request(&harness(dir.path(), None, None), &fixture, Some(control()), 1, None, Through::Projector), fixture.now).unwrap();
    let view = report["packet"]["in_view"].as_str().unwrap();
    assert!(view.contains("His domain, as he looks at it now:\nNew since 13 November:\n- GameCult/Lodur: merged \"Reflex: the knee bends first\", opened by nibu"), "{view}");
    let context = report["packet"]["context"].as_str().unwrap();
    assert!(!context.contains("Lodur"), "the Projector gets nothing of it: {context}");
    assert_eq!((report["domain"]["read"].clone(), report["domain"]["skipped"][0]["why"].clone()), (json!(true), json!("archived")), "{}", report["domain"]);
    assert!(!context.contains("Aetheria-legacy"), "a skipped repo is reported, never shown to her");

    let plain = room("quiet-beat.toml");
    let organs = Organs { persona: None, chat: Some(&plain), addressing: plain.addressee(), model: None, domain: plain.domain(), reads: None };
    let report = project(&organs, &fixture_request(&harness(dir.path(), None, None), &plain, Some(control()), 1, None, Through::Projector), plain.now).unwrap();
    assert!(report["packet"]["in_view"] == "" && report["domain"]["read"] == json!(false), "{}", report["domain"]);
}

/// Map 16.22.3, the wake as a loop, over a room fixture's recorded reads: the Interpreter names a read, code performs it
/// from the fixture, the Persona goes on from code's bridge with the result fenced, and the next call judges the new
/// segment. The third read is refused at `reads_per_wake` 2; a private read hands her no content.
#[test]
fn k24_her_wake_reads_by_intent_from_a_fixture_and_stops_at_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!(
        "{}\n[[read]]\nkind = \"repo\"\ntarget = \"GameCult/Lodur#12\"\ntext = \"READ-SENTINEL: the knee bends first.\"\n[[read]]\nkind = \"web\"\ntarget = \"http://example.org/private\"\nrefused = \"private\"\n",
        std::fs::read_to_string(fixtures().join("rooms/quiet-beat.toml")).unwrap()
    );
    let fixture = Fixture::parse(&text).unwrap();
    let persona = |prompt: &str| {
        if prompt.contains("READ-SENTINEL") && !prompt.contains("cannot read it") {
            "So the knee goes first. I want to look at http://example.org/private as well.".to_owned()
        } else if prompt.contains("cannot read it") {
            "Fine. I want to see what changed in GameCult/Lodur#14 instead.".to_owned()
        } else {
            "I want to see what changed in GameCult/Lodur#12, the knee one.".to_owned()
        }
    };
    let model = Scripted::new(persona).interpreting(|prompt| {
        let segment = prompt.rsplit("prose:\n").next().unwrap_or_default();
        let read = if segment.contains("http://example.org/private") {
            json!({ "kind": "web", "target": "http://example.org/private", "quote": "I want to look at http://example.org/private" })
        } else if segment.contains("Lodur#14") {
            json!({ "kind": "repo", "target": "GameCult/Lodur#14", "quote": "I want to see what changed" })
        } else {
            json!({ "kind": "repo", "target": "GameCult/Lodur#12", "quote": "I want to see what changed" })
        };
        json!({ "say": [], "gaps": [], "read": read }).to_string()
    });
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: Some(&model), domain: None, reads: fixture.reads() };
    let report = project(&organs, &fixture_request(&harness(dir.path(), None, Some(&model)), &fixture, Some(control()), 1, Some(1), Through::Interpreter), fixture.now).unwrap();
    let decision = &report["renders"][0]["interpreter"];
    let reads = decision["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 2, "{decision}");
    assert_eq!((reads[0]["ok"].clone(), reads[0]["what"].as_str(), reads[1]["ok"].clone(), reads[1]["failure"].as_str()), (json!(true), Some("GameCult/Lodur#12 on the forge"), json!(false), Some("private")), "{decision}");
    assert_eq!(decision["read_ended"], "reads_per_wake", "the third read is refused at the cap: {decision}");
    let calls = model.calls.borrow();
    let continuations: Vec<&String> = calls.iter().map(|(_, prompt)| prompt).filter(|prompt| !prompt.starts_with(SPEECH_OPENING) && (prompt.contains("Then he reads") || prompt.contains("Then he reaches"))).collect();
    assert_eq!(continuations.len(), 2, "one continuation per read");
    assert!(continuations[0].contains("Then he reads GameCult/Lodur#12 on the forge:\n\n````\nREAD-SENTINEL: the knee bends first.\n````"), "{}", continuations[0]);
    assert!(continuations[1].ends_with("Then he reaches for http://example.org/private and cannot read it: it is private."), "a private read hands her nothing: {}", continuations[1]);
    let prose = report["renders"][0]["persona"]["prose"].as_str().unwrap();
    assert_eq!((prose.matches("I want").count(), report["renders"][0]["persona"]["segments"].as_u64()), (3, Some(3)), "{prose}");
    assert!(report["packet"]["affordances"].as_array().unwrap().contains(&json!("read")));
    // Her next packet opens with what she read, without its content.
    let record = json!({ "interpreter": decision, "posted": [] });
    let told = crate::projection::outcome::outcome_of(&record, &crate::projection::select::Names::none()).unwrap().lines(crate::projection::select::forms(&control()));
    assert!(told.contains(&"- He read GameCult/Lodur#12 on the forge.".to_owned()) && !told.join("
").contains("in front of him now"), "{told:?}");
    assert!(told.iter().any(|line| line == "- He reached for http://example.org/private and could not read it: it is private."), "{told:?}");
    assert!(!told.join("\n").contains("READ-SENTINEL"), "no content in the outcome");
}

/// A room fixture with one recorded read, for the wake-loop tests.
fn reading_room(name: &str) -> Fixture {
    let text = format!(
        "{}\n[[read]]\nkind = \"repo\"\ntarget = \"GameCult/Lodur#12\"\ntext = \"LOOP-READ: the knee bends first.\"\n",
        std::fs::read_to_string(fixtures().join("rooms").join(name)).unwrap()
    );
    Fixture::parse(&text).unwrap()
}

/// One render of `fixture` through the Interpreter with `model`.
fn wake_of(fixture: &Fixture, model: &Scripted) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let organs = Organs { persona: None, chat: Some(fixture), addressing: fixture.addressee(), model: Some(model), domain: None, reads: fixture.reads() };
    project(&organs, &fixture_request(&harness(dir.path(), None, Some(model)), fixture, Some(control()), 1, Some(1), Through::Interpreter), fixture.now).unwrap()
}

/// Soul's p5: an Interpreter call that fails after a read fails that segment only. What the first segment decided stands
/// and goes out, and the simulator's record says the rest broke off.
#[test]
fn k24_a_failed_later_call_keeps_what_was_already_decided() {
    let fixture = reading_room("operator-warm.toml");
    let model = Scripted::new(|prompt| if prompt.contains("LOOP-READ") { "So the knee goes first.".into() } else { "<typed>Missed you too.</typed> I want to see what changed in GameCult/Lodur#12.".into() }).interpreting(|prompt| {
        if prompt.contains("Earlier in his moment") {
            return "not the contract".into();
        }
        json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null, "promises": [] }], "gaps": [], "read": { "kind": "repo", "target": "GameCult/Lodur#12", "quote": "I want to see what changed" } }).to_string()
    });
    let report = wake_of(&fixture, &model);
    let decision = &report["renders"][0]["interpreter"];
    assert!(decision.get("failed").is_none(), "{decision}");
    assert_eq!(decision["said"][0]["text"], "Missed you too.", "{decision}");
    assert_eq!((decision["later_failed"]["segment"].as_u64(), decision["later_failed"]["failed"].as_str()), (Some(2), Some("the answer is not the speech contract")), "{decision}");
    assert_eq!(decision["reads"][0]["ok"], true);
}

/// Soul at F.1 r9: the reply after a read gets her whole word budget, so a read is performed only when that fits the
/// wake's cap. A draft that runs past even the ceiling, or never closes, is cut before it opens (Soul's R5): the reply
/// after the read starts outside it, and she is told it was cut unfinished.
#[test]
fn k24_the_reply_after_a_read_gets_her_whole_budget_and_a_runaway_draft_is_cut_before_it_opens() {
    let fixture = reading_room("quiet-beat.toml");
    let words = crate::projection::tuning::Tuning::default().persona.words;
    let model = Scripted::new(|prompt| {
        if prompt.contains("LOOP-READ") {
            format!("<typed>Deru, I opened it and {}", "more ".repeat(250))
        } else {
            format!("I want to see what changed in GameCult/Lodur#12. {}", "filler ".repeat(200))
        }
    })
    .interpreting(|prompt| {
        let read = if prompt.contains("Earlier in his moment") { Value::Null } else { json!({ "kind": "repo", "target": "GameCult/Lodur#12", "quote": "I want to see what changed" }) };
        json!({ "say": [], "gaps": [], "read": read }).to_string()
    });
    let report = wake_of(&fixture, &model);
    let persona = &report["renders"][0]["persona"];
    let decision = &report["renders"][0]["interpreter"];
    assert_eq!(decision["reads"][0]["ok"], true, "a first segment at her whole budget still leaves the reply its own: {decision}");
    assert_eq!(persona["words"].as_u64(), Some(words as u64), "her first segment whole; the runaway draft is not in her stream: {persona}");
    assert!(!persona["prose"].as_str().unwrap().contains("<typed>"), "no unclosed draft in her stream: {persona}");
    assert!(decision["cut_by_cap"][0].as_str().is_some_and(|text| text.starts_with("Deru, I opened it")), "{decision}");
    let told = crate::projection::outcome::outcome_of(&json!({ "interpreter": decision, "posted": [] }), &crate::projection::select::Names::none()).unwrap().lines(crate::projection::select::forms(&control()));
    assert!(told.iter().any(|line| line.contains("finished writing")), "she is told: {told:?}");
}

/// Soul at F.1 (72 calls reported, 76 made): every call of a reading wake is in the usage totals, the continuations and
/// the earlier Interpreter calls too.
#[test]
fn k24_every_call_of_a_reading_wake_is_counted() {
    let fixture = reading_room("quiet-beat.toml");
    let model = Scripted::new(|prompt| if prompt.contains("LOOP-READ") { "So the knee goes first.".into() } else { "I want to see what changed in GameCult/Lodur#12.".into() }).interpreting(|prompt| {
        let read = if prompt.contains("Earlier in his moment") { Value::Null } else { json!({ "kind": "repo", "target": "GameCult/Lodur#12", "quote": "I want to see what changed" }) };
        json!({ "say": [], "gaps": [], "read": read }).to_string()
    });
    let report = wake_of(&fixture, &model);
    let counted: u64 = usage_total(std::slice::from_ref(&report)).values().map(|row| row["calls"]).sum();
    assert_eq!((counted, model.calls.borrow().len()), (5, 5), "projector, persona, interpreter, continuation, interpreter");
}

/// Soul at 7d43695: a read a cap or a rule refused is told to her next wake too, in code's words; what it was only when a
/// cap refused a read already resolved.
#[test]
fn k24_her_next_outcome_tells_her_of_reads_refused_by_a_cap_or_a_rule() {
    let fixture = reading_room("quiet-beat.toml");
    let model = Scripted::new(|prompt| if prompt.contains("LOOP-READ") { "So the knee goes first. I want to see what changed in GameCult/Lodur#13 too.".into() } else { "I want to see what changed in GameCult/Lodur#12.".into() }).interpreting(|prompt| {
        let target = if prompt.contains("Earlier in his moment") { "GameCult/Lodur#13" } else { "GameCult/Lodur#12" };
        json!({ "say": [], "gaps": [], "read": { "kind": "repo", "target": target, "quote": "I want to see what changed" } }).to_string()
    });
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("persona-tuning.toml"), "[interpreter]
reads_per_wake = 1
").unwrap();
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: Some(&model), domain: None, reads: fixture.reads() };
    let report = project(&organs, &fixture_request(&harness(dir.path(), None, Some(&model)), &fixture, Some(control()), 1, Some(1), Through::Interpreter), fixture.now).unwrap();
    let mut decision = report["renders"][0]["interpreter"].clone();
    assert_eq!(decision["read_refused"][0]["why"], "reads_per_wake", "{decision}");
    decision["read_refused"].as_array_mut().unwrap().push(json!({ "read": { "kind": "web", "target": "http://made.up/x", "quote": "x" }, "why": "web_address_not_in_front_of_her" }));
    let told = crate::projection::outcome::outcome_of(&json!({ "interpreter": decision, "posted": [] }), &crate::projection::select::Names::none()).unwrap().lines(crate::projection::select::forms(&control()));
    assert!(told.contains(&"- He reached for GameCult/Lodur#13 on the forge and it was not read: he has read as much as one turn reads.".to_owned()), "{told:?}");
    assert!(told.contains(&"- He reached for something to read and it was not read: the address was not in front of him.".to_owned()) && !told.join("\n").contains("made.up"), "a model's target is never told: {told:?}");
}

/// Soul's R5, Nibu r1: a list answer of about 180 words is posted whole: the cap runs on to the draft's closing mark,
/// within twice her budget; past that ceiling the draft is dropped cleanly and told as cut unfinished.
#[test]
fn r5_the_cap_never_cuts_inside_a_draft() {
    let words = crate::projection::tuning::Tuning::default().persona.words;
    let list: String = (1..=60).map(|n| format!("item{n} is fine; ")).collect();
    let answer = format!("Meta asked for the list, so here it is. {}<typed>Meta, the list: {list}that is all.</typed> Done.", "thinking ".repeat(20));
    let capped = crate::projection::narrate::cap_prose(&answer, words);
    assert!(capped.text.ends_with("that is all.</typed>") && capped.cut_drafts.is_empty(), "the draft whole: {}", capped.text);
    let runaway = format!("Lead-in words here. <typed>Meta, {}", "word ".repeat(2 * words + 10));
    let cut = crate::projection::narrate::cap_prose(&format!("{runaway}</typed>"), words);
    assert_eq!((cut.text.as_str(), cut.cut_drafts.first().is_some_and(|draft| draft.starts_with("Meta, word"))), ("Lead-in words here.", true), "{cut:?}");
    // Through the turn: the list is said whole.
    let fixture = room("operator-warm.toml");
    let reply = answer.clone();
    let model = Scripted::new(move |_| reply.clone());
    let report = wake_of(&fixture, &model);
    let said = report["renders"][0]["interpreter"]["said"][0]["text"].as_str().unwrap_or_default().to_owned();
    assert!(said.starts_with("Meta, the list:") && said.ends_with("that is all."), "{}", report["renders"][0]["interpreter"]);
}

/// Soul's R6 P1 and P3: the draft boundary is decided on the raw text at the word cut. A draft opening after a sentence
/// end past 60% of the budget, its first sentence running past the budget, is kept whole to its closing mark; a draft that
/// opens after the budget is not dropped silently but told as cut by the length limit.
#[test]
fn r6_no_draft_is_dropped_silently_at_the_cap() {
    let words = crate::projection::tuning::Tuning::default().persona.words;
    let thought: String = (1..=150).map(|n| format!("t{n} ")).collect::<String>().trim_end().to_owned() + ".";
    let draft: String = (1..=62).map(|n| format!("w{n} ")).collect();
    let late = format!("{thought} <typed>Meta, {draft}done</typed>");
    let capped = crate::projection::narrate::cap_prose(&late, words);
    assert!(capped.text.ends_with("done</typed>") && capped.cut_drafts.is_empty(), "kept whole to its closing mark: {capped:?}");
    let after: String = (1..=190).map(|n| format!("t{n} ")).collect();
    let beyond = crate::projection::narrate::cap_prose(&format!("{after}<typed>Meta, later words.</typed>"), words);
    assert_eq!((beyond.text.contains("<typed>"), beyond.cut_drafts.first().map(String::as_str)), (false, Some("Meta, later words.")), "{beyond:?}");
    // Through the turn: she is told the length limit cut it.
    let fixture = room("operator-warm.toml");
    let reply = format!("{after}<typed>Meta, later words.</typed>");
    let model = Scripted::new(move |_| reply.clone());
    let report = wake_of(&fixture, &model);
    let told = crate::projection::outcome::outcome_of(&json!({ "interpreter": report["renders"][0]["interpreter"], "posted": [] }), &crate::projection::select::Names::none()).unwrap().lines(crate::projection::select::forms(&control()));
    assert!(told.iter().any(|line| line.contains("the length limit cut it before he finished writing it") && line.contains("Meta, later words.")), "{told:?}");
}

/// Soul's R7: a back-off point inside a closed draft moves to its closing mark, so a short finished draft is said whole;
/// and every draft the cut leaves out is told, not only the first.
#[test]
fn r7_the_cap_never_backs_off_into_a_closed_draft_and_tells_every_draft_it_cuts() {
    let words = crate::projection::tuning::Tuning::default().persona.words;
    let thought: String = (1..=150).map(|n| format!("t{n} ")).collect();
    let tail: String = (1..=60).map(|n| format!("u{n} ")).collect();
    let text = format!("{thought}<typed>Meta, it went out. The file is there.</typed> {tail}");
    let capped = crate::projection::narrate::cap_prose(&text, words);
    assert!(capped.text.ends_with("The file is there.</typed>") && capped.cut_drafts.is_empty(), "the draft whole: {capped:?}");
    let many: String = (1..=190).map(|n| format!("t{n} ")).collect();
    let cut = crate::projection::narrate::cap_prose(&format!("{many}<typed>First late one.</typed> and <typed>Second late one.</typed>"), words);
    assert_eq!(cut.cut_drafts, ["First late one.", "Second late one."]);
    let told = crate::projection::outcome::outcome_of(&json!({ "interpreter": { "room": "#minds:gamecult.org", "said": [], "refused": [], "gaps": [], "heard": [], "cut_by_cap": cut.cut_drafts }, "posted": [] }), &crate::projection::select::Names::none()).unwrap().lines(crate::projection::select::forms(&control()));
    assert_eq!(told.iter().filter(|line| line.contains("the length limit cut it")).count(), 2, "{told:?}");
}
