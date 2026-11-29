use std::cell::RefCell;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use super::*;
use crate::address::is_for;
use crate::projection::narrate::{Answer, Failed, PROJECTOR_OPENING, Spent};

const HER: &str = "@eureka:gamecult.org";

pub(crate) fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/harness")
}

pub(crate) fn control() -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("states/control.json")).unwrap()).unwrap()
}

pub(crate) fn room(name: &str) -> Fixture {
    Fixture::load(&fixtures().join("rooms").join(name)).unwrap()
}

/// A recorded model: the Projector narrates a fixed line; the Persona stage answers by `persona(prompt)`. Every call is kept, with its usage counted.
pub(crate) struct Scripted {
    pub calls: RefCell<Vec<(String, String)>>,
    pub persona: Box<dyn Fn(&str) -> String>,
}

impl Scripted {
    pub(crate) fn new(persona: impl Fn(&str) -> String + 'static) -> Self {
        Self { calls: RefCell::default(), persona: Box::new(persona)}
    }

}

impl Model for Scripted {
    fn ask(&self, _request_id: &str, model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        self.calls.borrow_mut().push((model.to_owned(), prompt.to_owned()));
        let text = if prompt.starts_with(PROJECTOR_OPENING) {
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
            return if sent == prompt { Ok(answer.clone()) } else { Err(Failed { reason: "the connector refused the call: ReplayConflict".into(), outage: false, usage: None }) };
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

pub(crate) fn harness<'a>(dir: &Path, persona: Option<&'a dyn PersonaSource>, model: Option<&'a dyn Model>) -> Harness<'a> {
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
fn a_batch_runs_every_state_by_scenario_by_sample_into_one_report() {
    let dir = tempfile::tempdir().unwrap();
    let plan = dir.path().join("plan.toml");
    let rooms = fixtures().join("rooms");
    std::fs::write(
        &plan,
        format!(
            "samples = 2\nseed = 7\nthrough = \"persona\"\n[[state]]\nname = \"control\"\nfile = {:?}\n[[scenario]]\nname = \"quiet\"\nroom = {:?}\n[[scenario]]\nname = \"teased\"\nroom = {:?}\n",
            fixtures().join("states/control.json").display().to_string(),
            rooms.join("quiet-beat.toml").display().to_string(),
            rooms.join("mind-teases.toml").display().to_string()
        ),
    )
    .unwrap();
    // Kiko teasing him on a chat turn draws a line; a beat's room lines, which reach his Persona too (K13), do not. The
    // speech form names the room on both (K62), so it is no beat's mark.
    let model = Scripted::new(|prompt| if prompt.contains("Kiko") && !prompt.replace("#minds:gamecult.org, whole", "").contains("#minds:gamecult.org, ") { "Winter, still. He grins.".into() } else { "He lets the hour pass.".into() });
    let report = batch(&harness(dir.path(), Some(&NeverAsked), Some(&model)), &plan).unwrap();
    for heading in ["# Persona seed batch", "## Summary", "## control × quiet, sample 1 (seed 7)", "## control × quiet, sample 2 (seed 8)", "## control × teased, sample 2 (seed 8)", "## Total usage"] {
        assert!(report.contains(heading), "{heading}\n{report}");
    }
    assert!(report.contains("| control | teased | 2 |") && report.contains("| control | quiet | 2 |"), "{report}");
    assert!(report.contains("| claude-sonnet-5-5 | 8 | 80 | 16 |"), "eight calls, two a case, in the footer: {report}");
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

/// A room fixture with one recorded read, for the wake-loop tests.
fn reading_room(name: &str) -> Fixture {
    let text = format!(
        "{}\n[[read]]\nkind = \"repo\"\ntarget = \"GameCult/Lodur#12\"\ntext = \"LOOP-READ: the knee bends first.\"\n",
        std::fs::read_to_string(fixtures().join("rooms").join(name)).unwrap()
    );
    Fixture::parse(&text).unwrap()
}

