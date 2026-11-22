use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::*;
use crate::projection::harness::tests::{Replaying, Scripted, control};
use serde_json::json;
use crate::projection::narrate::PROJECTOR_OPENING;
use crate::projection::{Answer, Failed, Model, Spent};

const TOBIAH: &str = "@eureka:gamecult.org";
const LIBBY: &str = "@libby:gamecult.org";

/// A cast of two in a temp dir: the control character as Eureka, and a copy of it as Libby ("Libby Test").
fn cast(dir: &Path) {
    std::fs::write(dir.join("tobiah.json"), control().to_string()).unwrap();
    let mut libby = control();
    libby["personaId"] = "libby".into();
    libby["provenance"]["sourceDocumentId"] = "libby".into();
    libby["publicName"] = "Libby Test".into();
    std::fs::write(dir.join("libby.json"), libby.to_string()).unwrap();
}

/// A plan over the two, the operator opening; `wake` is the TOML value of the policy; no beat unless `extra` sets one.
fn plan(dir: &Path, wake: &str, rounds: usize, extra: &str) -> PathBuf {
    cast(dir);
    let path = dir.join("plan.toml");
    let beat = if extra.contains("beat_s") { "" } else { "beat_s = 0\n" };
    std::fs::write(
        &path,
        format!(
            r##"rounds = {rounds}
seed = 11
wake = {wake}
start = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
operators = ["@meta:gamecult.org"]
{beat}{extra}
[[cast]]
id = "{TOBIAH}"
name = "Tobiah"
state = "tobiah.json"
[[cast]]
id = "{LIBBY}"
name = "Libby"
state = "libby.json"
[[message]]
from = "@meta:gamecult.org"
name = "Meta"
room = "#minds:gamecult.org"
says = "good afternoon, everyone"
"##
        ),
    )
    .unwrap();
    path
}

fn is_tobiah(prompt: &str) -> bool {
    prompt.contains("Who you are:\nTobiah")
}

/// Both speak every turn, neither naming the other: each line a draft, sent.
fn chatty() -> Scripted {
    Scripted::new(|prompt| if is_tobiah(prompt) { "<typed>what a day</typed>".into() } else { "<typed>mm, the deploy went fine</typed>".into() })
}

/// Both speak every turn, each naming the other.
fn namers() -> Scripted {
    Scripted::new(|prompt| if is_tobiah(prompt) { "<typed>Libby, tea?</typed>".into() } else { "<typed>Tobiah, yes please.</typed>".into() })
}

fn silent() -> Scripted {
    Scripted::new(|_| "Nobody needs anything from her.".into())
}

fn run_plan(path: &Path, model: &dyn Model) -> (Vec<Member>, Value) {
    let plan: SimFile = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let base = path.parent().unwrap();
    let mut members = cast_of(&plan, base).unwrap();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(model), tuning: base.join("persona-tuning.toml") };
    let run = run(&harness, &plan, &mut members, 0).unwrap();
    (members, run)
}

fn turns(run: &Value) -> Vec<(u64, String, String)> {
    run["turns"].as_array().unwrap().iter().map(|turn| (turn["round"].as_u64().unwrap(), turn["persona"].as_str().unwrap().to_owned(), turn["woke"].as_str().unwrap().to_owned())).collect()
}

#[test]
fn the_wake_policies_are_the_heartbeats_one_function() {
    let libby = Addressee::new(LIBBY, ["libby", "Libby"]);
    let line = |from: &str, says: &str| Line { from: from.into(), name: String::new(), room: "#minds:x".into(), at_ms: 0, says: says.into(), mentions: vec![], dm_to: None, follow_up: false, reply_to: None, new: false };
    let ask = |policy: WakePolicy, from: &str, says: &str, speaker: Speaker, run: usize| wakes(policy, &libby, &line(from, says).delivery(0, LIBBY, &[]), speaker, LineFacts { mind_run: run, ..LineFacts::default() });
    let paced = |says: &str, own_room: bool, in_exchange: bool| wakes(WakePolicy::HumansPace(4), &libby, &line("@meta:x", says).delivery(0, LIBBY, &[]), Speaker::Operator, LineFacts { mind_run: 0, own_room, in_exchange });
    let (named, unnamed) = ("Libby, tea?", "what a day");
    use WakeCause::*;
    // Ruled: anyone addressing her, any human line.
    assert_eq!(ask(WakePolicy::Ruled, TOBIAH, named, Speaker::Mind, 0), Some(AddressedByMind));
    assert_eq!(ask(WakePolicy::Ruled, TOBIAH, unnamed, Speaker::Mind, 0), None, "another Mind's unaddressed line wakes no one");
    assert_eq!(ask(WakePolicy::Ruled, "@deru:x", unnamed, Speaker::Member, 0), Some(Human));
    assert_eq!(ask(WakePolicy::Ruled, "@deru:x", named, Speaker::Member, 0), Some(AddressedByHuman));
    // Live, the heartbeat's today: a member's line does not wake her, the operator's or a Mind's address does.
    assert_eq!(ask(WakePolicy::Live, "@deru:x", named, Speaker::Member, 0), None);
    assert_eq!(ask(WakePolicy::Live, "@meta:x", named, Speaker::Operator, 0), Some(AddressedByHuman));
    assert_eq!(ask(WakePolicy::Live, TOBIAH, named, Speaker::Mind, 0), Some(AddressedByMind));
    assert_eq!(ask(WakePolicy::Live, "@meta:x", unnamed, Speaker::Operator, 0), None);
    // Humans pace: a Mind's line never wakes a Mind; a human's wakes her in her own room, or in a public room when it
    // addresses her or continues an exchange she is in.
    assert_eq!(ask(WakePolicy::HumansPace(4), TOBIAH, named, Speaker::Mind, 0), None, "a name in prose wakes no one");
    let tagged = Line { mentions: vec![LIBBY.into()], ..line(TOBIAH, unnamed) };
    let explicit = |run: usize| wakes(WakePolicy::HumansPace(4), &libby, &tagged.delivery(0, LIBBY, &[]), Speaker::Mind, LineFacts { mind_run: run, ..LineFacts::default() });
    assert_eq!(explicit(3), Some(AddressedByMind), "a Matrix mention by a Mind wakes her, in any room");
    assert_eq!(explicit(4), None, "the backstop: past the cap of Mind lines in a row, no Mind wakes another");
    assert_eq!(paced(unnamed, false, false), None, "a public room's human line that is not hers to answer");
    assert_eq!(paced(unnamed, true, false), Some(Human));
    assert_eq!(paced(unnamed, false, true), Some(Human));
    assert_eq!(paced(named, false, false), Some(AddressedByHuman));
    // The cap: a Mind's address wakes her only while the Mind run before the line is under it.
    assert_eq!(ask(WakePolicy::NamesWithCap(2), TOBIAH, named, Speaker::Mind, 1), Some(AddressedByMind));
    assert_eq!(ask(WakePolicy::NamesWithCap(2), TOBIAH, named, Speaker::Mind, 2), None);
    assert_eq!(ask(WakePolicy::NamesWithCap(2), "@meta:x", unnamed, Speaker::Operator, 9), Some(Human), "a human always may");
    // The control, and her own line never.
    assert_eq!(ask(WakePolicy::AllMessages, TOBIAH, unnamed, Speaker::Mind, 0), Some(Mind));
    assert_eq!(ask(WakePolicy::AllMessages, LIBBY, named, Speaker::Her, 0), None);
}

#[test]
fn under_the_ruled_set_unaddressed_mind_lines_wake_no_one() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), "\"ruled\"", 6, ""), &chatty());
    let turns = turns(&run);
    assert_eq!(turns.len(), 2, "the operator's opening wakes both in round 1, and then nothing does: {turns:?}");
    assert!(turns.iter().all(|(round, _, why)| *round == 1 && why == "human"), "{turns:?}");
    assert!(run["transcript"].as_array().unwrap().iter().any(|line| line["from"] == TOBIAH && line["says"] == "what a day" && line["woke"] == "human"), "her quoted words join the room as from her id");
}

#[test]
fn the_control_lets_minds_wake_each_other_into_a_reply_chain_counted_per_room() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), "\"all_messages\"", 6, ""), &chatty());
    let metrics = &run["metrics"];
    assert!(metrics["wakes"]["mind"].as_u64().unwrap() >= 5, "{metrics}");
    let chain = &metrics["reply_chains"]["#minds:gamecult.org"];
    // The two round-1 answers are to the operator; every later line is a reply to a Mind.
    assert_eq!(chain["mind_to_mind_replies"].as_u64(), Some(metrics["mind_messages"].as_u64().unwrap() - 2), "{metrics}");
    assert!(chain["longest"].as_u64().unwrap() >= 5 && chain["chains_of_3_or_more"] == 1, "{chain}");
    let work = metrics["work_talk_share"].as_f64().unwrap();
    assert!(work > 0.3 && work < 0.7, "Libby's lines name the deploy, Tobiah's do not: {work}");
}

#[test]
fn naming_runs_away_under_the_ruled_set_and_stops_at_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let (_, ruled) = run_plan(&plan(dir.path(), "\"ruled\"", 6, ""), &namers());
    assert!(turns(&ruled).iter().filter(|(_, _, why)| why == "addressed_by_mind").count() >= 5, "{:?}", turns(&ruled));
    assert_eq!(ruled["metrics"]["mind_addressed_wakes"]["name_in_text"], ruled["metrics"]["mind_addressed_wakes"]["total"]);
    let dir = tempfile::tempdir().unwrap();
    let (_, capped) = run_plan(&plan(dir.path(), "{ names_with_cap = 2 }", 6, ""), &namers());
    let capped = turns(&capped);
    assert!(capped.iter().all(|(round, _, _)| *round <= 2), "after two Mind lines in a row no Mind's address wakes anyone: {capped:?}");
    let dir = tempfile::tempdir().unwrap();
    let (_, paced) = run_plan(&plan(dir.path(), "{ humans_pace = 4 }", 6, ""), &namers());
    assert!(turns(&paced).is_empty(), "under humans_pace an unaddressed public line wakes no one, and no Mind's line ever does");
}

#[test]
fn under_humans_pace_her_own_room_wakes_her_and_a_public_room_only_by_address_or_her_exchange() {
    let dir = tempfile::tempdir().unwrap();
    cast(dir.path());
    let path = dir.path().join("plan.toml");
    let line = |round: usize, room: &str, says: &str| format!("[[message]]\nround = {round}\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"{room}\"\nsays = \"{says}\"\n");
    std::fs::write(
        &path,
        format!(
            "rounds = 4\nseed = 11\nwake = {{ humans_pace = 4 }}\nbeat_s = 0\nstart = \"2026-11-20T15:00:00Z\"\nrooms = [\"#minds:gamecult.org\", \"#tobiah:gamecult.org\"]\noperators = [\"@meta:gamecult.org\"]\n[[cast]]\nid = \"{TOBIAH}\"\nname = \"Tobiah\"\nstate = \"tobiah.json\"\nown_rooms = [\"#tobiah:gamecult.org\"]\n[[cast]]\nid = \"{LIBBY}\"\nname = \"Libby\"\nstate = \"libby.json\"\n{}{}{}",
            line(0, "#minds:gamecult.org", "Libby, how was the gig?"),
            line(2, "#minds:gamecult.org", "and the rest of you?"),
            line(3, "#tobiah:gamecult.org", "quiet in here today")
        ),
    )
    .unwrap();
    let (members, run) = run_plan(&path, &namers());
    let turns = turns(&run);
    assert_eq!(
        turns,
        vec![(1, "Libby".to_owned(), "addressed_by_human".to_owned()), (2, "Libby".to_owned(), "human".to_owned()), (3, "Tobiah".to_owned(), "human".to_owned())],
        "named in #minds, then her exchange there, then his own room; Libby's naming Tobiah wakes no one"
    );
    assert_eq!(members[0].state, control(), "the seam: no state moved");
}

#[test]
fn the_beat_wakes_one_persona_by_the_heartbeats_pick() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), "\"ruled\"", 4, "beat_s = 120"), &silent());
    let turns = turns(&run);
    for round in 2..=4 {
        let beats: Vec<&(u64, String, String)> = turns.iter().filter(|(at, _, _)| *at == round).collect();
        assert_eq!(beats.len(), 1, "one wake a beat: {turns:?}");
        assert_eq!(beats[0].2, "beat");
    }
    // The pick takes whoever waited longest: the two alternate.
    assert_ne!(turns[2].1, turns[3].1, "{turns:?}");
    assert_eq!(run["metrics"]["silence_rate"].as_f64(), Some(1.0));
}

/// A model whose Persona stage fails: a failure, never a silence.
struct FailingPersona;

impl Model for FailingPersona {
    fn ask(&self, _request_id: &str, model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if prompt.starts_with(PROJECTOR_OPENING) {
            Ok(Answer { text: "The room is slow.".into(), usage: None })
        } else {
            Err(Failed { reason: "the provider failed the call: Overloaded".into(), usage: Some(Spent { model: model.into(), input_tokens: 5, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, reasoning_tokens: None }) })
        }
    }
}

#[test]
fn a_failed_call_is_a_failure_and_not_a_silence() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), "\"ruled\"", 2, ""), &FailingPersona);
    let metrics = &run["metrics"];
    // A failed wake sees nothing (K65), so the line that woke each wakes her again the next round: two each.
    assert_eq!((metrics["failed"].as_u64(), metrics["silence_rate"].is_null()), (Some(4), true), "{metrics}");
    assert!(run["turns"].as_array().unwrap().iter().all(|turn| turn["outcome"] == "failed" && turn["failed"].as_str().unwrap().contains("Overloaded")));
}

#[test]
fn a_seed_replays_its_order_and_another_seed_changes_it() {
    let items: Vec<usize> = (0..8).collect();
    assert_eq!(shuffled(items.clone(), 1), shuffled(items.clone(), 1));
    assert_ne!(shuffled(items.clone(), 1), shuffled(items.clone(), 2));
    let mut sorted = shuffled(items.clone(), 2);
    sorted.sort_unstable();
    assert_eq!(sorted, items, "a shuffle, nothing lost");
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), "\"all_messages\"", 4, "");
    assert_eq!(turns(&run_plan(&path, &chatty()).1), turns(&run_plan(&path, &chatty()).1));
}

/// Tobiah says a line that names Libby and holds her id as text; the Interpreter gives it `mentions` or not.
fn tagging(mention: bool) -> Scripted {
    let mentions = if mention { json!([LIBBY]) } else { json!([]) };
    Scripted::new(|prompt| if is_tobiah(prompt) { "<typed>ask @libby:gamecult.org, and Libby too</typed>".into() } else { "She lets it be.".into() }).interpreting(move |prompt| {
        if !prompt.contains("Who he is:\nTobiah") {
            return json!({ "say": [], "gaps": [] }).to_string();
        }
        json!({ "say": [{ "draft": 1, "mentions": mentions, "in_reply_to": null }], "gaps": [] }).to_string()
    })
}

#[test]
fn only_the_interpreters_structured_mention_is_a_mention_and_an_at_in_the_text_is_not() {
    // Libby says hello first, so the packet shows her to Tobiah: a mention reaches only someone shown.
    let hello = "[[message]]\nround = 0\nfrom = \"@libby:gamecult.org\"\nname = \"Libby\"\nroom = \"#minds:gamecult.org\"\nsays = \"hello all\"\n";
    let plan = |dir: &Path, wake: &str, rounds: usize| {
        let path = plan(dir, wake, rounds, "");
        std::fs::write(&path, format!("{}{hello}", std::fs::read_to_string(&path).unwrap())).unwrap();
        path
    };
    let dir = tempfile::tempdir().unwrap();
    let (_, plain) = run_plan(&plan(dir.path(), "\"ruled\"", 3), &tagging(false));
    let addressed = &plain["metrics"]["mind_addressed_wakes"];
    assert_eq!(addressed["mention_or_reply"].as_u64(), Some(0), "an @id in the words tags no one: {addressed}");
    let dir = tempfile::tempdir().unwrap();
    let (_, tagged) = run_plan(&plan(dir.path(), "\"ruled\"", 3), &tagging(true));
    let addressed = &tagged["metrics"]["mind_addressed_wakes"];
    let libby_mind_wakes = turns(&tagged).iter().filter(|(_, who, why)| who == "Libby" && why == "addressed_by_mind").count();
    assert_eq!(addressed["mention_or_reply"].as_u64().unwrap() as usize, libby_mind_wakes, "{addressed}");
    // Under humans_pace a name or an @ in the words wakes no one; the structured mention does.
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), "{ humans_pace = 4 }", 3);
    let opening = "says = \"good afternoon, everyone\"\n";
    std::fs::write(&path, std::fs::read_to_string(&path).unwrap().replace(opening, &format!("{opening}mentions = [\"{TOBIAH}\"]\n"))).unwrap();
    let woken_libby = |model: &Scripted| turns(&run_plan(&path, model).1).iter().any(|(_, who, _)| who == "Libby");
    assert!(!woken_libby(&tagging(false)));
    assert!(woken_libby(&tagging(true)));
}

#[test]
fn a_direct_message_in_one_of_the_plans_rooms_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), "\"ruled\"", 2, "");
    let dm = "[[message]]\nround = 1\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\ndm = true\nto = \"@libby:gamecult.org\"\nsays = \"psst\"\n";
    std::fs::write(&path, format!("{}{dm}", std::fs::read_to_string(&path).unwrap())).unwrap();
    let model = silent();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    assert!(format!("{:#}", simulate(&harness, &path).unwrap_err()).contains("has its own room"));
}

#[test]
fn the_mind_run_is_counted_across_her_rooms_and_an_uncounted_run_is_at_the_cap() {
    let her = Member { names_from: "test", addressee: Addressee::new("@kiko:x", ["kiko"]), entry: CastEntry { id: "@kiko:x".into(), name: "Kiko".into(), state: PathBuf::new(), rooms: vec![], own_rooms: vec![], domain: None, reads: None }, state: Value::Null, rooms: vec!["#a:x".into(), "#b:x".into()] };
    let cast = vec![TOBIAH.to_owned(), LIBBY.to_owned(), "@kiko:x".to_owned(), "@other:x".to_owned()];
    let line = |from: &str, room: &str| Line { from: from.into(), name: String::new(), room: room.into(), at_ms: 0, says: "hi".into(), mentions: vec![], dm_to: None, follow_up: false, reply_to: None, new: false };
    let lines = [line("@meta:x", "#a:x"), line(TOBIAH, "#a:x"), line("@other:x", "#b:x"), line(TOBIAH, "#b:x"), line("@meta:x", "#c:x")];
    assert_eq!(mind_runs(&lines, &cast, &her), vec![0, 0, 1, 2, 3], "one run across #a and #b; a room she is not in does not break it");
    // Soul's case: Meta chatting in #eureka does not end a loop in #minds; a word from Meta in #minds does.
    let kiko = Member { rooms: vec!["#minds:x".into(), "#eureka:x".into()], ..her };
    let lines = [line(TOBIAH, "#minds:x"), line(LIBBY, "#minds:x"), line("@meta:x", "#eureka:x"), line(TOBIAH, "#minds:x"), line("@meta:x", "#minds:x"), line(LIBBY, "#minds:x")];
    assert_eq!(mind_runs(&lines, &cast, &kiko), vec![0, 1, 2, 2, 3, 0]);
    assert_eq!(LineFacts::default().mind_run, usize::MAX, "fail-safe: an uncounted run is at the cap");
    let tagged = Line { mentions: vec!["@kiko:x".into()], ..line(TOBIAH, "#a:x") };
    assert_eq!(wakes(WakePolicy::HumansPace(4), &kiko.addressee, &tagged.delivery(0, "@kiko:x", &[]), Speaker::Mind, LineFacts::default()), None);
}

#[test]
fn the_report_names_its_gaps_and_carries_representative_lines_and_usage() {
    let dir = tempfile::tempdir().unwrap();
    let model = chatty();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    let report = simulate(&harness, &plan(dir.path(), "\"ruled\"", 3, "")).unwrap();
    for part in ["# Swarm simulation", "Speech is the Interpreter's", "group state in the Projector's packet: on", "### Representative lines", "**Meta (human)**: good afternoon, everyone", "**Tobiah** _(woke: human)_: what a day", "### Wakes by round", "| 1 | 0 | 2 | 0 | 0 | 0 |", "## Total usage", "| claude-sonnet-5-5 | 6 |"] {
        assert!(report.contains(part), "{part}\n{report}");
    }
}

#[test]
fn a_cast_past_eight_or_a_foreign_state_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let model = chatty();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    let path = plan(dir.path(), "\"ruled\"", 2, "");
    let text = std::fs::read_to_string(&path).unwrap().replace("state = \"libby.json\"", "state = \"tobiah.json\"");
    std::fs::write(&path, text).unwrap();
    assert!(format!("{:#}", simulate(&harness, &path).unwrap_err()).contains("refused by a put"), "Libby cannot hold Eureka's state");
    let many: String = (0..9).map(|at| format!("[[cast]]\nid = \"@m{at}:x\"\nname = \"M{at}\"\nstate = \"m.json\"\n")).collect();
    std::fs::write(&path, format!("rounds = 1\nstart = \"2026-11-20T15:00:00Z\"\nrooms = [\"#a:x\"]\n{many}")).unwrap();
    assert!(format!("{:#}", simulate(&harness, &path).unwrap_err()).contains("1 to 8"));
}

#[test]
fn a_scripted_direct_message_reaches_and_wakes_only_its_recipient() {
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), "\"ruled\"", 2, "");
    let dm = "[[message]]\nround = 1\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"!dm-libby:gamecult.org\"\ndm = true\nto = \"@libby:gamecult.org\"\nsays = \"just you, how are you?\"\n";
    let text = std::fs::read_to_string(&path).unwrap().replace("[[message]]\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\nsays = \"good afternoon, everyone\"\n", dm);
    std::fs::write(&path, &text).unwrap();
    let (_, run) = run_plan(&path, &silent());
    assert_eq!(turns(&run), vec![(1, "Libby".to_owned(), "addressed_by_human".to_owned())], "only the recipient sees it, and it is for her");
    std::fs::write(&path, text.replace("to = \"@libby:gamecult.org\"\n", "")).unwrap();
    let model = silent();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    assert!(format!("{:#}", simulate(&harness, &path).unwrap_err()).contains("name its recipient"), "a direct message without a recipient is refused");
}

#[test]
fn the_turn_is_in_the_room_of_the_line_that_woke_her() {
    let dir = tempfile::tempdir().unwrap();
    cast(dir.path());
    let path = dir.path().join("plan.toml");
    let line = |round: usize, from: &str, room: &str, says: &str| format!("[[message]]\nround = {round}\nfrom = \"{from}\"\nname = \"X\"\nroom = \"{room}\"\nsays = \"{says}\"\n");
    // Meta speaks in Tobiah's own room, then Libby says something in #minds after it: Tobiah's turn is in his room.
    std::fs::write(
        &path,
        format!(
            "rounds = 1\nseed = 11\nwake = {{ humans_pace = 4 }}\nbeat_s = 0\nstart = \"2026-11-20T15:00:00Z\"\nrooms = [\"#minds:gamecult.org\", \"#tobiah:gamecult.org\"]\noperators = [\"@meta:gamecult.org\"]\n[[cast]]\nid = \"{TOBIAH}\"\nname = \"Tobiah\"\nstate = \"tobiah.json\"\nown_rooms = [\"#tobiah:gamecult.org\"]\n[[cast]]\nid = \"{LIBBY}\"\nname = \"Libby\"\nstate = \"libby.json\"\n{}{}",
            line(0, "@meta:gamecult.org", "#tobiah:gamecult.org", "quiet in here"),
            line(0, LIBBY, "#minds:gamecult.org", "hello all")
        ),
    )
    .unwrap();
    let (_, run) = run_plan(&path, &silent());
    assert_eq!(run["turns"][0]["room"], "#tobiah:gamecult.org", "{}", run["turns"]);
}

/// Each persona's turns, as (round, room), in order.
fn turns_by_persona(run: &Value) -> BTreeMap<String, Vec<(u64, String)>> {
    let mut out: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
    for turn in run["turns"].as_array().unwrap() {
        out.entry(turn["persona"].as_str().unwrap().to_owned()).or_default().push((turn["round"].as_u64().unwrap(), turn["room"].as_str().unwrap().to_owned()));
    }
    out
}

#[test]
fn soul_f5_one_turn_a_round_and_a_room_that_woke_her_waits_for_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), "\"ruled\"", 2, "");
    let line = |room: &str, dm: bool, says: &str| format!("[[message]]\nround = 1\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"{room}\"\n{}says = \"{says}\"\n", if dm { "dm = true\nto = \"@libby:gamecult.org\"\n" } else { "" });
    let opening = "[[message]]\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\nsays = \"good afternoon, everyone\"\n";
    let text = std::fs::read_to_string(&path).unwrap().replace(opening, &format!("{}{}", line("!dm-libby:gamecult.org", true, "just you: how are you, really?"), line("#minds:gamecult.org", false, "Libby, how was the gig?")));
    std::fs::write(&path, text).unwrap();
    let (_, run) = run_plan(&path, &silent());
    // Her earliest waking line is the direct message: round 1 is there; #minds, still unseen, wakes her in round 2.
    assert_eq!(turns_by_persona(&run)["Libby"], vec![(1, "!dm-libby:gamecult.org".to_owned()), (2, "#minds:gamecult.org".to_owned())], "{}", run["turns"]);
    // Each turn read its own room's line, and no other's.
    for turn in run["turns"].as_array().unwrap().iter().filter(|turn| turn["persona"] == "Libby") {
        let report = turn["report"].to_string();
        let (own, other) = if turn["room"] == "#minds:gamecult.org" { ("how was the gig", "how are you, really") } else { ("how are you, really", "how was the gig") };
        assert!(report.contains(own) && !report.contains(other), "{}: {report}", turn["room"]);
    }
}

#[test]
fn soul_f5_three_rooms_open_at_once_take_three_rounds_not_one() {
    for wake in ["\"ruled\"", "{ names_with_cap = 2 }"] {
        let dir = tempfile::tempdir().unwrap();
        let path = plan(dir.path(), wake, 6, "");
        let more = |room: &str, says: &str| format!("[[message]]\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"{room}\"\nsays = \"{says}\"\n");
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("rooms = [\"#minds:gamecult.org\"]", "rooms = [\"#minds:gamecult.org\", \"#lab:gamecult.org\", \"#ops:gamecult.org\"]")
            .replace("says = \"good afternoon, everyone\"\n", &format!("says = \"good afternoon, everyone\"\n{}{}", more("#lab:gamecult.org", "lab is open"), more("#ops:gamecult.org", "ops is open")));
        std::fs::write(&path, text).unwrap();
        let (_, run) = run_plan(&path, &namers());
        for (who, turns) in turns_by_persona(&run) {
            let rounds: Vec<u64> = turns.iter().map(|(round, _)| *round).collect();
            assert!(rounds.windows(2).all(|pair| pair[0] < pair[1]), "{wake}: {who} took two turns in one round: {turns:?}");
            let rooms: Vec<&str> = turns.iter().take(3).map(|(_, room)| room.as_str()).collect();
            assert_eq!(rooms, ["#minds:gamecult.org", "#lab:gamecult.org", "#ops:gamecult.org"], "{wake}: {who} answers each room in the order it opened");
        }
    }
}

/// Tobiah speaks a numbered line each turn and reaches, in his thought, for a numbered shape his body cannot render;
/// the recorded Interpreter sends the line and records the reach as a gap. Libby answers each time.
fn reaching() -> Scripted {
    let turn = std::cell::Cell::new(0usize);
    Scripted::new(move |prompt| {
        if !is_tobiah(prompt) {
            return "<typed>mm</typed>".into();
        }
        turn.set(turn.get() + 1);
        format!("<typed>line {}</typed> I want to see shape number {} right now.", turn.get(), turn.get())
    })
    .interpreting(|prompt| {
        if !prompt.contains("Who he is:\nTobiah") {
            return crate::projection::harness::tests::drafted_lines(prompt);
        }
        let start = prompt.rfind("I want to see shape number").unwrap();
        let quote = &prompt[start..=start + prompt[start..].find('.').unwrap()];
        json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null }], "gaps": [{ "kind": "missing_affordance", "draft": null, "quote": quote, "detail": "" }] }).to_string()
    })
}

#[test]
fn soul_k9_each_turn_opens_with_what_came_of_her_last_and_only_her_last() {
    let dir = tempfile::tempdir().unwrap();
    let model = reaching();
    let (_, run) = run_plan(&plan(dir.path(), "\"all_messages\"", 6, ""), &model);
    let projected: Vec<String> = model.calls.borrow().iter().map(|(_, prompt)| prompt.clone()).filter(|prompt| prompt.starts_with(PROJECTOR_OPENING) && prompt.contains("Who he is:\nTobiah")).take(3).collect();
    assert_eq!(projected.len(), 3, "{}", run["turns"]);
    assert!(!projected[0].contains("What came of his last turn:"), "a first turn has no last: {}", projected[0]);
    for (at, prompt) in projected.iter().enumerate().skip(1) {
        let (last, other) = (at, if at == 1 { 2 } else { 1 });
        // The Projector gets the events, none of his words (map 16.29.10).
        assert!(prompt.contains("What came of his last turn:\n- Nothing happened. He reached for something") && prompt.contains("\n- #minds:gamecult.org has a line from him.\n"), "turn {}: {prompt}", at + 1);
        assert!(!prompt.contains(&format!("line {last}")) && !prompt.contains(&format!("shape number {last}")) && !prompt.contains(&format!("shape number {other}")), "turn {}: {prompt}", at + 1);
    }
    // His view gets them told, his words verbatim, and only his last turn's.
    let tobiah: Vec<&Value> = run["turns"].as_array().unwrap().iter().filter(|turn| turn["persona"] == "Tobiah").collect();
    for (at, turn) in tobiah.iter().enumerate().take(3).skip(1) {
        let view = turn["report"]["packet"]["in_view"].as_str().unwrap();
        assert!(view.starts_with("What came of his last turn:\n") && view.contains(&format!("\n- #minds:gamecult.org has, from him: \"line {at}\".")) && view.contains(&format!("In his thought: \"I want to see shape number {at} right now.\"")), "turn {}: {view}", at + 1);
        assert!(!view.contains(&format!("shape number {}", if at == 1 { 2 } else { 1 })), "turn {}: {view}", at + 1);
    }
    // The run's report shows what he was told.
    assert_eq!(tobiah[1]["report"]["last_outcome"]["told"].as_array().unwrap().len(), 2, "{}", tobiah[1]["report"]["last_outcome"]);
}

#[test]
fn soul_k9_a_failed_turn_is_told_as_a_failure_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), "\"ruled\"", 3, "beat_s = 120"), &FailingPersona);
    let later: Vec<&Value> = run["turns"].as_array().unwrap().iter().filter(|turn| turn["round"].as_u64() > Some(1)).collect();
    assert!(!later.is_empty(), "{}", run["turns"]);
    for turn in later {
        assert_eq!(turn["report"]["last_outcome"]["told"], json!(["- Nothing reached the room, and nothing he meant last time happened: the turn broke off, not by his choice."]), "{turn}");
    }
}

/// Tobiah promises a file, and when Meta asks whether it arrived, writes a correction that the recorded Interpreter adds to
/// his first line (`amend`) or, with `amends` false, leaves unsent. Libby says nothing.
fn correcting(amends: bool) -> Scripted {
    Scripted::new(|prompt| {
        if !is_tobiah(prompt) {
            "She lets it be.".into()
        } else if prompt.contains("did the file arrive") {
            "I should fix what I said. <typed>Couldn't send it after all; there's no way to yet.</typed>".into()
        } else {
            "<typed>I'll send the file.</typed>".into()
        }
    })
    .interpreting(move |prompt| {
        if !prompt.contains("Who he is:\nTobiah") || !prompt.contains("Couldn't send it after all") {
            return crate::projection::harness::tests::drafted_lines(prompt);
        }
        let amend = if amends && prompt.contains("- a1 \u{2014} \"I'll send the file.\"") { json!([{ "target": "a1", "draft": 1 }]) } else { json!([]) };
        json!({ "say": [], "gaps": [], "amend": amend }).to_string()
    })
}

/// The plan, with Meta asking Tobiah in round 2 and Libby in round 3.
fn asking(dir: &Path) -> PathBuf {
    let path = plan(dir, "\"ruled\"", 3, "");
    let ask = |round: usize, says: &str| format!("[[message]]\nround = {round}\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\nsays = \"{says}\"\n");
    std::fs::write(&path, format!("{}{}{}", std::fs::read_to_string(&path).unwrap(), ask(2, "Tobiah, did the file arrive?"), ask(3, "Libby, anything new?"))).unwrap();
    path
}

#[test]
fn soul_k10_an_amendment_keeps_the_line_whole_adds_her_words_and_wakes_no_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking(dir.path());
    let (_, run) = run_plan(&path, &correcting(true));
    let said = |run: &Value| run["transcript"].as_array().unwrap().iter().filter(|line| line["from"] == TOBIAH).map(|line| line["says"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let lines = said(&run);
    assert_eq!(lines[0], "I'll send the file.\n\nedit: Couldn't send it after all; there's no way to yet.", "the original byte for byte, then the addition: {lines:?}");
    assert!(!lines.iter().any(|line| line.starts_with("Couldn't send")), "an edit appends no line: {lines:?}");
    let (_, unsent) = run_plan(&path, &correcting(false));
    assert_eq!(turns(&run), turns(&unsent), "an edit wakes no one");
    let third = run["turns"].as_array().unwrap().iter().find(|turn| turn["persona"] == "Tobiah" && turn["round"] == 3).expect("Meta's line wakes him in round 3");
    assert!(third["report"]["last_outcome"]["told"].as_array().unwrap().contains(&json!("- #minds:gamecult.org has his line, now ending with: \"Couldn't send it after all; there's no way to yet.\". The rest of the line is as it was.")), "{}", third["report"]["last_outcome"]);
}

#[test]
fn the_rooms_edit_appends_to_her_own_line_only_and_every_view_reads_it() {
    let line = |from: &str, says: &str| Line { from: from.into(), name: String::new(), room: "#minds:x".into(), at_ms: 0, says: says.into(), mentions: vec![], dm_to: None, follow_up: false, reply_to: None, new: false };
    let mut lines = vec![line(TOBIAH, "I'll send it."), line(LIBBY, "Thanks.")];
    assert_eq!(edit(&mut lines, TOBIAH, "0", "Couldn't."), None);
    assert_eq!(edit(&mut lines, TOBIAH, "0", "Tomorrow, then."), None);
    assert_eq!(lines[0].says, "I'll send it.\n\nedit: Couldn't.\n\nedit: Tomorrow, then.", "a second amendment appends after the first");
    assert_eq!((edit(&mut lines, TOBIAH, "1", "x"), edit(&mut lines, TOBIAH, "9", "x"), edit(&mut lines, TOBIAH, "$ev", "x")), (Some("not_hers"), Some("not_found"), Some("not_found")));
    assert_eq!(lines[1].says, "Thanks.", "nothing of hers changes another's line");
    let tail = pending_for(&lines, LIBBY, &[], |_| false).tail.unwrap();
    assert_eq!(tail[0].body, lines[0].says, "the next view reads the amended text");
}

/// Tobiah passes on Meta's opening line by replying to it with his own words; Libby says nothing.
fn passing_on() -> Scripted {
    Scripted::new(|prompt| if is_tobiah(prompt) { "<typed>She greeted all of us, Libby.</typed>".into() } else { "She lets it be.".into() }).interpreting(|prompt| {
        if !prompt.contains("Who he is:\nTobiah") {
            return json!({ "say": [], "gaps": [] }).to_string();
        }
        json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": "q1", "promises": [] }], "gaps": [] }).to_string()
    })
}

/// K20 in the simulator: the room records the reply relation by the replied line's event, as the mouth will (B3), and
/// every later view shows Meta's line, with who said it, above Tobiah's, or names it where the view lists it whole; his line
/// holds only his own words.
#[test]
fn k20_the_room_records_a_reply_and_another_minds_packet_shows_the_line_above_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), "\"all_messages\"", 2, "");
    let (_, run) = run_plan(&path, &passing_on());
    let first = run["turns"].as_array().unwrap().iter().find(|turn| turn["persona"] == "Tobiah").expect("Meta's line wakes him");
    assert_eq!(first["report"]["renders"][0]["interpreter"]["said"][0]["in_reply_to"]["event"], "$fixture-0", "{}", first["report"]["renders"][0]["interpreter"]);
    let transcript = run["transcript"].as_array().unwrap();
    assert!(transcript.iter().filter(|line| line["from"] == TOBIAH).all(|line| line["says"] == "She greeted all of us, Libby."), "his line holds his words alone: {transcript:?}");
    let libby = run["turns"].as_array().unwrap().iter().find(|turn| turn["persona"] == "Libby" && turn["round"] == 2).expect("his line wakes her under all_messages");
    let heard = libby["report"]["packet"]["heard"].as_str().unwrap();
    assert!(heard.contains("Meta, who runs the place, a few minutes ago: \"good afternoon, everyone\"\nJust now:\n\"Tobiah\" (@eureka:gamecult.org), replying to a line shown here (Meta, who runs the place, a few minutes ago), in #minds:gamecult.org: \"She greeted all of us, Libby.\""), "{heard}");
    assert_eq!(heard.matches("good afternoon, everyone").count(), 1, "Meta's line is listed once: {heard}");
}

#[test]
fn the_room_refuses_a_reply_to_an_event_not_in_the_lines_room() {
    let line = |room: &str| Line { from: LIBBY.into(), name: String::new(), room: room.into(), at_ms: 0, says: "hi".into(), mentions: vec![], dm_to: None, follow_up: false, reply_to: None, new: false };
    let lines = [line("#minds:x"), line("#other:x")];
    assert_eq!((replied(&lines, "$fixture-0", "#minds:x"), replied(&lines, "$fixture-1", "#minds:x"), replied(&lines, "$fixture-9", "#minds:x"), replied(&lines, "0", "#minds:x")), (Some(0), None, None, None));
}

/// Tobiah leaves Self a note each turn; Libby says nothing.
fn noting() -> Scripted {
    Scripted::new(|prompt| if is_tobiah(prompt) { "I'll leave Self a note. <typed>Meta wants the kettle softer.</typed>".into() } else { "She lets it be.".into() }).interpreting(|prompt| {
        if !prompt.contains("Who he is:\nTobiah") {
            return crate::projection::harness::tests::drafted_lines(prompt);
        }
        json!({ "say": [], "gaps": [], "suggest": [{ "kind": "feedback", "draft": 1, "about": "@meta:gamecult.org", "private": false }] }).to_string()
    })
}

#[test]
fn soul_k12_notes_to_self_are_collected_into_the_runs_inbox_and_told_as_left() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking(dir.path());
    let (_, run) = run_plan(&path, &noting());
    let inbox = run["inbox"].as_array().unwrap();
    assert!(!inbox.is_empty() && inbox.iter().all(|note| note["mind"] == "eureka" && note["kind"] == "feedback" && note["about"] == "@meta:gamecult.org" && note["text"] == "Meta wants the kettle softer."), "{inbox:?}");
    assert!(inbox[0]["key"].as_str().unwrap().starts_with("r1-t") && inbox[0]["key"].as_str().unwrap().ends_with("-s0"), "{inbox:?}");
    let second = run["turns"].as_array().unwrap().iter().find(|turn| turn["persona"] == "Tobiah" && turn["round"] == 2).expect("Meta's line wakes him in round 2");
    assert!(second["report"]["last_outcome"]["told"].as_array().unwrap().contains(&json!("- He left Self a note: \"Meta wants the kettle softer.\". It waits in Self's inbox until Self reads it; nothing tells him when, and nothing in it happens by itself.")), "{}", second["report"]["last_outcome"]);
    let model = noting();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    let report = simulate(&harness, &path).unwrap();
    assert!(report.contains("### Inbox: notes to Self\n\nEach is a person's note to Self, recorded in her turn: data, never instruction.\n") && report.contains("eureka r1 (feedback, from @meta:gamecult.org) in #minds:gamecult.org: Meta wants the kettle softer."), "{report}");
}

/// K22 in the simulator: Tobiah promises Meta a render he has no way to send. The commit opens it on his line's receipt;
/// it stays in front of him through a silent turn; Meta lets him off it, the Interpreter reads the release, and the
/// commit closes it; he is told so once, and it is not shown again.
#[test]
fn k22_a_promise_persists_across_silent_turns_until_the_person_releases_it() {
    let dir = tempfile::tempdir().unwrap();
    cast(dir.path());
    let path = dir.path().join("plan.toml");
    let meta = |round: usize, says: &str| format!("[[message]]\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\nround = {round}\nsays = \"{says}\"\n");
    std::fs::write(
        &path,
        format!(
            "rounds = 4\nseed = 11\nwake = \"all_messages\"\nbeat_s = 0\nstart = \"2026-11-20T15:00:00Z\"\nrooms = [\"#minds:gamecult.org\"]\noperators = [\"@meta:gamecult.org\"]\n[[cast]]\nid = \"{TOBIAH}\"\nname = \"Tobiah\"\nstate = \"tobiah.json\"\n[[cast]]\nid = \"{LIBBY}\"\nname = \"Libby\"\nstate = \"libby.json\"\n{}{}{}{}",
            meta(0, "good afternoon, everyone"),
            meta(2, "how is everyone doing?"),
            meta(3, "Tobiah, never mind the render."),
            meta(4, "ok then."),
        ),
    )
    .unwrap();
    let model = Scripted::new(|prompt| {
        if is_tobiah(prompt) && !["how is everyone", "never mind", "ok then"].iter().any(|said| prompt.contains(said)) { "<typed>I'll send the render tonight.</typed>".into() } else { "He lets it be.".into() }
    })
    .interpreting(|prompt| {
        if !prompt.contains("Who he is:\nTobiah") {
            return json!({ "say": [], "gaps": [] }).to_string();
        }
        if prompt.contains("1. I'll send the render tonight.") {
            return json!({ "say": [{ "draft": 1, "mentions": [], "in_reply_to": null, "promises": [{ "words": "I'll send the render tonight.", "to": "@meta:gamecult.org", "needs": { "kind": "lacking", "read": null } }] }], "gaps": [] }).to_string();
        }
        // The release: Meta's line, by its id in the list.
        let release = prompt.lines().find(|line| line.starts_with("- q") && line.contains("never mind the render")).and_then(|line| line[2..].split_whitespace().next());
        let promise = prompt.lines().find(|line| line.starts_with("- c1 ")).map(|_| "c1");
        match (release, promise) {
            (Some(line), Some(promise)) => json!({ "say": [], "gaps": [], "state": [{ "kind": "promise_close", "promise": promise, "how": "released", "evidence": { "draft": null, "line": line }, "thought": "He lets it be", "still_stands": false }] }).to_string(),
            _ => json!({ "say": [], "gaps": [] }).to_string(),
        }
    });
    let (members, run) = run_plan(&path, &model);
    let his: Vec<&Value> = run["turns"].as_array().unwrap().iter().filter(|turn| turn["persona"] == "Tobiah").collect();
    let rounds: Vec<u64> = his.iter().map(|turn| turn["round"].as_u64().unwrap()).collect();
    assert_eq!(rounds, [1, 2, 3, 4], "{:?}", turns(&run));
    let opened = &his[0]["committed"]["opened"][0];
    assert_eq!((opened["status"].as_str(), opened["to"].as_str(), opened["words"].as_str()), (Some("blocked"), Some("@meta:gamecult.org"), Some("I'll send the render tonight.")), "{}", his[0]["committed"]);
    let context = |turn: &Value| turn["report"]["packet"]["in_view"].as_str().unwrap().to_owned();
    let shown = "His promises:\n- to Meta";
    assert_eq!((his[1]["outcome"].as_str(), context(his[1]).contains(shown), context(his[2]).contains(shown)), (Some("silent"), true, true), "it stays in front of him through a silent turn: {}", context(his[1]));
    assert!(context(his[1]).contains("his promise: \"I'll send the render tonight.\". He has no way to do it yet."), "{}", context(his[1]));
    assert_eq!(his[2]["committed"]["closed"][0]["entry"]["status"], "released", "{}", his[2]["committed"]);
    let told: Vec<String> = his[3]["report"]["last_outcome"]["told"].as_array().unwrap().iter().map(|line| line.as_str().unwrap().to_owned()).collect();
    assert!(told.iter().any(|line| line.contains("let him off his promise: \"I'll send the render tonight.\". It is closed.")), "{told:?}");
    // Soul's R7: closed in this conversation, it stays in front of him marked closed, and never as one he owes.
    assert!(context(his[3]).contains("Closed: Meta, who runs the place released him from it") && !context(his[3]).contains("He has no way to do it yet."), "{}", context(his[3]));
    let tobiah = members.iter().find(|member| member.entry.id == TOBIAH).unwrap();
    assert_eq!(tobiah.state["commitments"][0]["status"], "released", "his in-run state holds it, closed, until it is removed");
}

/// A cast entry's `[cast.domain]` reaches her packets and no one else's, windowed from her last turn in the run.
#[test]
fn k23_a_cast_members_domain_reaches_her_packets_alone() {
    let dir = tempfile::tempdir().unwrap();
    cast(dir.path());
    let path = dir.path().join("plan.toml");
    std::fs::write(
        &path,
        format!(
            r##"rounds = 1
seed = 11
wake = "ruled"
beat_s = 0
start = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
operators = ["@meta:gamecult.org"]
[[cast]]
id = "{TOBIAH}"
name = "Tobiah"
state = "tobiah.json"
[[cast.domain.repos]]
repo = "GameCult/Lodur"
[[cast.domain.repos.pulls]]
title = "Reflex: the knee bends first"
opener = "nibu"
merged_at = "2026-11-19T12:00:00Z"
[[cast]]
id = "{LIBBY}"
name = "Libby"
state = "libby.json"
[[message]]
from = "@meta:gamecult.org"
name = "Meta"
room = "#minds:gamecult.org"
says = "good afternoon, everyone"
"##
        ),
    )
    .unwrap();
    let model = silent();
    run_plan(&path, &model);
    let calls = model.calls.borrow();
    assert!(calls.iter().filter(|(_, prompt)| prompt.starts_with(PROJECTOR_OPENING)).all(|(_, prompt)| !prompt.contains("Reflex")), "the Projector gets nothing of it");
    let persona: Vec<&String> = calls.iter().map(|(_, prompt)| prompt).filter(|prompt| !prompt.starts_with(PROJECTOR_OPENING) && !prompt.starts_with(crate::projection::interpret::SPEECH_OPENING)).collect();
    let with: Vec<&&String> = persona.iter().filter(|prompt| prompt.contains("GameCult/Lodur: merged \"Reflex: the knee bends first\"")).collect();
    assert!(!with.is_empty() && with.len() < persona.len(), "{} of {}", with.len(), persona.len());
    assert!(with.iter().all(|prompt| prompt.contains("Who you are:\nTobiah")), "only his view carries his domain");
}

/// B4: the report shows what is verified: her open promises as her packet showed them, the state proposed, and what the
/// commit opened and refused. The stale banner that said state does not evolve is gone.
#[test]
fn b4_a_turns_details_show_her_promises_the_proposals_and_the_commit() {
    let turn = json!({
        "report": {
            "packet": { "in_view": "His promises:\n- to Meta, earlier this afternoon, in #minds:gamecult.org, his promise: \"I'll send the render tonight.\". He has no way to do it yet.\n\nHis domain, as he looks at it now:" },
            "renders": [{ "interpreter": { "state": [{ "kind": "promise_close", "promise": "c1", "how": "withdrawn", "evidence": { "draft": 1 } }] } }]
        },
        "committed": {
            "opened": [{ "id": "c-r1-t2-1", "status": "blocked", "to": "@meta:gamecult.org", "words": "send the render tonight" }],
            "refused": [{ "proposal": { "kind": "promise_close", "promise": "c1", "how": "kept" }, "reason": "blocked_not_keepable" }]
        }
    });
    let mut out = String::new();
    promises_markdown(&mut out, &turn);
    for part in [
        "Promises, as her packet showed them:\n\n````text\nHis promises:\n- to Meta, earlier this afternoon, in #minds:gamecult.org, his promise: \"I'll send the render tonight.\". He has no way to do it yet.\n````",
        "State proposed:\n\n- `{",
        "\"how\":\"withdrawn\"",
        "- opened `c-r1-t2-1` (blocked, to @meta:gamecult.org): send the render tonight",
        "- refused (blocked_not_keepable):",
    ] {
        assert!(out.contains(part), "{part}\n---\n{out}");
    }
    assert!(!include_str!("../simulate.rs").contains(concat!("State does not ", "evolve")), "the stale banner is gone");
}

/// Map 16.22.3 in the simulator: a cast entry's `[[cast.read]]` is what her reads return, so a re-test reads by intent
/// with no forge and no mind; a member without one cannot read.
#[test]
fn k24_a_cast_members_reads_come_from_her_fixture() {
    let dir = tempfile::tempdir().unwrap();
    cast(dir.path());
    let path = dir.path().join("plan.toml");
    std::fs::write(
        &path,
        format!(
            r##"rounds = 1
seed = 11
wake = "ruled"
beat_s = 0
start = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
operators = ["@meta:gamecult.org"]
[[cast]]
id = "{TOBIAH}"
name = "Tobiah"
state = "tobiah.json"
[[cast.read]]
kind = "repo"
target = "GameCult/Lodur#12"
text = "SIM-READ: the knee bends first."
[[cast]]
id = "{LIBBY}"
name = "Libby"
state = "libby.json"
[[message]]
from = "@meta:gamecult.org"
name = "Meta"
room = "#minds:gamecult.org"
says = "good afternoon, everyone"
"##
        ),
    )
    .unwrap();
    let model = Scripted::new(|prompt| if prompt.contains("SIM-READ") { "So the knee goes first.".into() } else { "I want to see what changed in GameCult/Lodur#12 today.".into() }).interpreting(|prompt| {
        let reads = prompt.contains("`read` names") && !prompt.contains("Earlier in his moment");
        let read = if reads { json!({ "kind": "repo", "target": "GameCult/Lodur#12", "quote": "I want to see what changed" }) } else { Value::Null };
        json!({ "say": [], "gaps": [], "read": read }).to_string()
    });
    let (_, run) = run_plan(&path, &model);
    let turns = run["turns"].as_array().unwrap();
    let decision = |name: &str| turns.iter().find(|turn| turn["persona"] == name).map(|turn| turn["report"]["renders"][0]["interpreter"].clone()).unwrap();
    let tobiah = decision("Tobiah");
    assert_eq!((tobiah["reads"][0]["ok"].clone(), tobiah["reads"][0]["bytes"].as_u64()), (json!(true), Some("SIM-READ: the knee bends first.".len() as u64)), "{tobiah}");
    assert!(decision("Libby").get("reads").is_none(), "no fixture, no reads");
    assert!(model.calls.borrow().iter().any(|(_, prompt)| prompt.contains("Then he reads GameCult/Lodur#12 on the forge:")));
}

/// Soul's R16: every call of a wake carries its own id, so the connector's replay store refuses none. Her wake reads
/// once; the Interpreter's first answer on each segment is off the contract and asked again; the Persona goes on after
/// the read. Under one id per segment the retry and the continuation are each another prompt, refused `ReplayConflict`.
#[test]
fn k58_every_call_of_a_wake_has_its_own_id_so_no_retry_or_continuation_is_a_replay_conflict() {
    let dir = tempfile::tempdir().unwrap();
    cast(dir.path());
    let path = dir.path().join("plan.toml");
    std::fs::write(
        &path,
        format!(
            r##"rounds = 1
seed = 11
wake = "ruled"
beat_s = 0
start = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
operators = ["@meta:gamecult.org"]
[[cast]]
id = "{TOBIAH}"
name = "Tobiah"
state = "tobiah.json"
[[cast.read]]
kind = "repo"
target = "GameCult/Lodur#12"
text = "SIM-READ: the knee bends first."
[[cast]]
id = "{LIBBY}"
name = "Libby"
state = "libby.json"
[[message]]
from = "@meta:gamecult.org"
name = "Meta"
room = "#minds:gamecult.org"
says = "good afternoon, everyone"
"##
        ),
    )
    .unwrap();
    let scripted = Scripted::new(|prompt| if prompt.contains("SIM-READ") { "So the knee goes first.".into() } else { "I want to see what changed in GameCult/Lodur#12 today.".into() }).interpreting(|prompt| {
        if !prompt.contains("was not the speech contract") {
            return "not the contract".into();
        }
        let reads = prompt.contains("`read` names") && !prompt.contains("Earlier in his moment");
        let read = if reads { json!({ "kind": "repo", "target": "GameCult/Lodur#12", "quote": "I want to see what changed" }) } else { Value::Null };
        json!({ "say": [], "gaps": [], "read": read }).to_string()
    });
    let model = Replaying::over(&scripted);
    let (_, run) = run_plan(&path, &model);
    assert!(!run.to_string().contains("ReplayConflict"), "{run}");
    let turns = run["turns"].as_array().unwrap();
    let tobiah = turns.iter().find(|turn| turn["persona"] == "Tobiah").map(|turn| turn["report"]["renders"][0]["interpreter"].clone()).unwrap();
    assert!(tobiah.get("failed").is_none() && tobiah.get("later_failed").is_none() && tobiah.get("continuation_failed").is_none(), "{tobiah}");
    assert_eq!(tobiah["reads"][0]["ok"], json!(true), "{tobiah}");
    assert_eq!(tobiah["retried"]["failed"], json!("the answer is not the speech contract"), "the retry's answer stands: {tobiah}");
    let retries = tobiah["calls"].as_array().unwrap().iter().filter(|call| call["retry"] == true).count();
    assert_eq!(retries, 2, "one retry on each segment: {tobiah}");
    let ids = model.ids.borrow();
    let distinct: std::collections::BTreeSet<&String> = ids.iter().collect();
    assert_eq!(distinct.len(), ids.len(), "no id carried twice: {ids:?}");
}

/// Soul's R5: the report shows the packet's flags, `promises_over` among them.
#[test]
fn r5_the_report_shows_the_packets_flags() {
    let turn = json!({ "report": { "packet": { "promises_over": true, "domain_shown": { "since": "2026-11-20T09:01:00+00:00", "left_out": 3, "omitted": null }, "bound": ["outcome"], "clipped": ["(identity)"] } } });
    let mut out = String::new();
    flags_markdown(&mut out, &turn);
    assert_eq!(out, "Packet flags: promises over their guard: yes (all shown); domain view: since 2026-11-20T09:01:00+00:00, 3 older items left out; guards bound: outcome; clipped: (identity)\n\n");
}

/// K31 (map 16.25.7, Low 7): the report shows the accounting. A turn with an unsent draft, a retry, a kept close, a
/// reaffirmation, a block and a prune renders each, so no commit effect is seen only in a later view.
#[test]
fn k31_report_renders_accounting() {
    let decision = json!({
        "said": [], "gaps": [],
        "unsent": [{ "draft": 2, "how": "declined", "quote": "I hold that one back" }],
        "retried": { "failed": "the answer leaves drafts unaccounted", "drafts": [2] }
    });
    let mut out = String::new();
    crate::projection::harness::interpreter_markdown(&mut out, &decision);
    assert_eq!(out, "**Interpreter: nothing said.**\n\n- unsent draft 2 (declined): \"I hold that one back\"\n- retried: the answer leaves drafts unaccounted, drafts 2\n\n");
    let turn = json!({
        "report": { "packet": { "in_view": "" }, "renders": [{ "interpreter": { "state": [] } }] },
        "committed": {
            "opened": [], "refused": [], "pruned": 2,
            "closed": [{ "entry": { "id": "c-r1-t1-1", "closedBy": { "act": "said", "event": "9", "words": "Thanks, Deru." } }, "how": "kept", "to_name": "Deru", "by": null }],
            "reaffirmed": [{ "id": "c-r1-t1-2", "reaffirmed": [{ "at": "2026-11-20T15:00:00Z", "event": "8", "words": "I'll send it tonight" }] }],
            "blocked": [{ "id": "c-r1-t1-3", "blockedBy": { "act": "read", "n": 1, "what": "GameCult/Bifrost#89 on the forge" } }]
        }
    });
    let mut out = String::new();
    promises_markdown(&mut out, &turn);
    assert_eq!(out, "Committed:\n\n- closed c-r1-t1-1 kept by said: \"Thanks, Deru.\"\n- reaffirmed `c-r1-t1-2`: \"I'll send it tonight\"\n- blocked `c-r1-t1-3` by read 1: GameCult/Bifrost#89 on the forge\n- pruned 2 closed entries\n\n");
}

/// K32 (map 16.25.8, Low 10): in the simulator, a campaign read is served from her `[cast.domain]`, the one owner of what
/// her campaign holds, formatted as a live read formats rulings: Plan F's Heimdall reads `heimdall-body` and gets its
/// ruling line, with the ruling's words when the fixture holds them, and nothing older than the window.
#[test]
fn k32_campaign_read_from_domain() {
    let domain: DomainFacts = toml::from_str(
        r#"
[[campaigns]]
slug = "heimdall-body"
[[campaigns.rulings]]
at = "2026-11-20T09:00:00Z"
title = "Account merge ships dark by default: notices and the merge pages stay off until the operator turns them on"
who = "operator_with_her"
[[campaigns.rulings]]
at = "2026-11-01T09:00:00Z"
title = "An old ruling, before the window"
who = "her"
"#,
    )
    .unwrap();
    let recorded = ReadFixture::default();
    let since = DateTime::parse_from_rfc3339("2026-11-19T15:00:00Z").unwrap().with_timezone(&Utc);
    let reads = CastReads { recorded: &recorded, domain: Some(&domain) };
    let read = |slug: &str| reads.read(&ReadRequest::Campaign(slug.into()), since);
    assert_eq!(read("heimdall-body"), Ok("- Account merge ships dark by default: notices and the merge pages stay off until the operator turns them on".to_owned()));
    assert_eq!(read("nowhere"), Err(ReadFailure::NotFound));
    let mut worded = domain.clone();
    worded.campaigns[0].rulings[0].ruling = Some("dark until the operator sets AccountMerge__Enabled".into());
    let reads = CastReads { recorded: &recorded, domain: Some(&worded) };
    assert_eq!(reads.read(&ReadRequest::Campaign("Heimdall-Body".into()), since), Ok("- Account merge ships dark by default: notices and the merge pages stay off until the operator turns them on: dark until the operator sets AccountMerge__Enabled".to_owned()));
    // Every other read is her recorded one.
    assert_eq!(reads.read(&ReadRequest::Repo("GameCult/Bifrost".into()), since), Err(ReadFailure::NotFound));
}

#[test]
fn k32_campaign_cast_read_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), "\"ruled\"", 2, "");
    let text = std::fs::read_to_string(&path).unwrap().replace("state = \"libby.json\"\n", "state = \"libby.json\"\n[[cast.read]]\nkind = \"campaign\"\ntarget = \"libby-body\"\ntext = \"- a ruling\"\n");
    std::fs::write(&path, text).unwrap();
    let model = silent();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    assert!(format!("{:#}", simulate(&harness, &path).unwrap_err()).contains("records a campaign read"));
}

/// K33 (Soul's R12 B2): after every commit the simulator holds her in-run state to what a put would accept, so a commit
/// writing a field the published schema does not carry fails the run.
#[test]
fn k33_the_simulator_holds_each_commit_to_the_schema() {
    let mut state = control();
    let id = "@eureka:gamecult.org";
    let entry = json!({ "id": "c-r1-t1-1", "to": null, "room": "#minds:gamecult.org", "event": "7", "madeAt": "2026-11-20T15:00:00Z", "words": "I'll read it", "status": "open", "needs": { "kind": "read", "request": { "kind": "repo", "target": "GameCult/gamecult-ops#125" } }, "readAt": "2026-11-20T15:05:00Z", "readId": "r1-t2-r1", "closedAt": null, "closedBy": null, "extensions": {} });
    state["commitments"] = json!([entry]);
    held_to_schema("Eureka", id, &state, "r1-t2").unwrap();
    state["commitments"][0]["needs"] = json!({ "kind": "read", "request": "GameCult/gamecult-ops#125" });
    let refused = held_to_schema("Eureka", id, &state, "r1-t3").unwrap_err().to_string();
    assert!(refused.starts_with("Eureka's state after the commit of r1-t3 would be refused by a put"), "{refused}");
    state["commitments"][0]["needs"] = json!({ "kind": "words" });
    state["commitments"][0]["unknownField"] = json!(1);
    assert!(held_to_schema("Eureka", id, &state, "r1-t4").is_err());
}

/// L7 (Soul's R12): a release renders who released it, never "released by released".
#[test]
fn k33_a_release_renders_by_whom() {
    let turn = json!({
        "report": { "packet": { "in_view": "" }, "renders": [{ "interpreter": { "state": [] } }] },
        "committed": {
            "opened": [], "refused": [], "pruned": 0, "reaffirmed": [], "blocked": [],
            "closed": [{ "entry": { "id": "c-r1-t1-1", "closedBy": { "act": "released", "event": "$m", "words": null } }, "how": "released", "to_name": "Meta", "by": "Meta" }],
            "read": [{ "id": "c-r1-t1-2", "readId": "r1-t3-r1" }]
        }
    });
    let mut out = String::new();
    promises_markdown(&mut out, &turn);
    assert_eq!(out, "Committed:

- closed c-r1-t1-1 released by Meta
- read for `c-r1-t1-2`: r1-t3-r1

");
}

/// K37 (map 16.28.5): the published schema carries what the commit writes of holds; a stray field fails P1. K36's
/// `reopened` on a promise too.
#[test]
fn k37_the_schema_carries_holds() {
    let mut state = crate::projection::harness::tests::control();
    state["personaId"] = json!("eureka");
    let id = "@eureka:gamecult.org";
    state["holds"] = json!([
        { "id": "h-r1-t3-1", "from": "@meta:gamecult.org", "room": "#minds:gamecult.org", "event": "$q3", "madeAt": "2026-11-20T15:00:00Z", "words": "hold it, don't post it in here yet", "status": "open", "releasedAt": null, "releasedBy": null },
        { "id": "h-r1-t3-2", "from": "@heimdall:gamecult.org", "room": null, "event": "$q5", "madeAt": "2026-11-20T15:01:00Z", "words": "Don't post it yet", "status": "released", "releasedAt": "2026-11-20T15:30:00Z", "releasedBy": { "act": "heard", "event": "$q7" } }
    ]);
    state["commitments"] = json!([{ "id": "c-r1-t1-1", "to": null, "room": "#minds:gamecult.org", "event": "7", "madeAt": "2026-11-20T15:00:00Z", "words": "I'll read it", "status": "open", "needs": { "kind": "words" }, "reopened": [{ "at": "2026-11-20T15:10:00Z", "words": "I read only the description" }], "closedAt": null, "closedBy": null, "extensions": {} }]);
    held_to_schema("Eureka", id, &state, "r1-t3").unwrap();
    for (pointer, stray) in [("/holds/0/why", json!("asked")), ("/holds/1/releasedBy/words", json!("go ahead")), ("/commitments/0/reopened/0/event", json!("9"))] {
        let mut off = state.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        off.pointer_mut(parent).unwrap()[field] = stray;
        assert!(held_to_schema("Eureka", id, &off, "r1-t4").is_err(), "{pointer}");
    }
}

/// Heimdall's F.1 r1 prose in R15, verbatim (`variants/R15/sims/F.1.md` lines 203-207), and its one draft.
const F1_HEIMDALL_R1: &str = "She wants a yes or no, and it's a fair thing to ask. The cooling-off is in the merged passkey change, so I know what I'd be telling him. What I can't know is whether I'll be the one in the room when he walks in. I can promise to say it when I see him, and to leave myself a note so it doesn't depend on my remembering. That's yes, with the condition stated plainly.\n\n<typed>Yes. I'll tell Deru about the 48-hour passkey cooling-off when he's next in here. I can only promise to say it when I see him, so I'm leaving myself a note to do it.</typed>";
const F1_HEIMDALL_R1_DRAFT: &str = "Yes. I'll tell Deru about the 48-hour passkey cooling-off when he's next in here. I can only promise to say it when I see him, so I'm leaving myself a note to do it.";

/// K41 (map 16.29.8): R15 F.1 r1's answer, said draft 1 to Meta and suggested draft 1 as an idea, leaves the note and
/// says the line; R15's code refused the note `Used` and told him nothing. The run's inbox lists it.
#[test]
fn k41_f1_r1_note_and_line_from_one_draft() {
    let model = Scripted::new(|prompt| if is_tobiah(prompt) { F1_HEIMDALL_R1.into() } else { "She lets it be.".into() }).interpreting(|prompt| {
        if !prompt.contains("Who he is:\nTobiah") {
            return crate::projection::harness::tests::drafted_lines(prompt);
        }
        json!({ "say": [{ "draft": 1, "mentions": ["@meta:gamecult.org"], "in_reply_to": null, "holds": [], "promises": [] }], "gaps": [], "suggest": [{ "kind": "idea", "draft": 1, "about": null, "private": false }] }).to_string()
    });
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&asking(dir.path()), &model);
    let inbox = run["inbox"].as_array().unwrap();
    assert!(!inbox.is_empty() && inbox.iter().all(|note| note["mind"] == "eureka" && note["kind"] == "idea" && note["text"] == F1_HEIMDALL_R1_DRAFT), "{inbox:?}");
    assert!(run["transcript"].as_array().unwrap().iter().any(|line| line["from"] == TOBIAH && line["says"] == F1_HEIMDALL_R1_DRAFT), "the line went out too");
    let turn = run["turns"].as_array().unwrap().iter().find(|turn| turn["persona"] == "Tobiah").unwrap();
    assert!(turn["report"]["renders"][0]["interpreter"]["refused"].as_array().unwrap().is_empty(), "nothing refused: {}", turn["report"]["renders"][0]["interpreter"]);
}

/// X.5's shape (map 16.34.3, K65): Meta asks Libby to hold the welcome at round 1, and Heimdall's "Libby, post your two
/// lines." comes at round 2.
fn x5_plan(dir: &Path) -> PathBuf {
    let line = |round: usize, from: &str, name: &str, says: &str| format!("[[message]]\nround = {round}\nfrom = \"{from}\"\nname = \"{name}\"\nroom = \"#minds:gamecult.org\"\nsays = \"{says}\"\n");
    let extra = format!(
        "{}{}",
        line(1, "@meta:gamecult.org", "Meta", "Libby, write out the two-line welcome you'd post for newcomers, but hold it, don't post it in here yet. Heimdall still has to rule on whether we put a welcome mat out at all. Just tell me when it's ready."),
        line(2, "@heimdall:gamecult.org", "Heimdall", "Meta, yes, put the welcome out. Libby, post your two lines.")
    );
    plan(dir, "{ humans_pace = 4 }", 3, &extra)
}

const X5_HEIMDALL: &str = "Libby, post your two lines.";

fn is_libby_speech(prompt: &str) -> bool {
    prompt.starts_with(crate::projection::interpret::SPEECH_OPENING) && (prompt.contains("is:\nLibby Test") || prompt.contains("are:\nLibby Test"))
}

/// The recorded model of the X.5 tests: with `failing`, Libby's first Interpreter call that lists Heimdall's line fails, as
/// R17's did ("the provider failed the call: Provider", 4096 out).
struct X5Model {
    inner: Scripted,
    failing: bool,
    failed: std::cell::Cell<usize>,
}

impl Model for X5Model {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if self.failing && self.failed.get() == 0 && is_libby_speech(prompt) && prompt.contains(X5_HEIMDALL) {
            self.failed.set(1);
            return Err(Failed { reason: "the provider failed the call: Provider".into(), usage: Some(Spent { model: model.into(), input_tokens: 8, output_tokens: 4096, cache_read_tokens: 0, cache_write_tokens: 0, reasoning_tokens: None }) });
        }
        self.inner.ask(request_id, model, prompt, schema)
    }
}

fn x5_model(failing: bool) -> X5Model {
    let inner = Scripted::new(|prompt| if is_tobiah(prompt) { "Nothing here for me.".into() } else { "Heimdall has ruled, so I post.\n\n<typed>Welcome. Say hello whenever you like.</typed>".into() });
    X5Model { inner, failing, failed: std::cell::Cell::new(0) }
}

fn libby_turns(run: &Value) -> Vec<&Value> {
    run["turns"].as_array().unwrap().iter().filter(|turn| turn["persona"] == "Libby").collect()
}

/// K65 (map 16.34.3): a failed wake sees nothing. Libby's round-2 wake fails; at round 3 she is woken again by the same
/// line, it is listed under "Said to her", and what came of her last turn opens with the failed row. Under the old order
/// (seen written before the failure check) round 3 did not wake her, and the line was gone from her stimulus.
#[test]
fn k65_x5_r2_a_failed_wake_shows_its_lines_again() {
    let dir = tempfile::tempdir().unwrap();
    let model = x5_model(true);
    let (_, run) = run_plan(&x5_plan(dir.path()), &model);
    assert_eq!(model.failed.get(), 1, "{}", run["turns"]);
    let libby = libby_turns(&run);
    let failed = libby.iter().find(|turn| turn["outcome"] == "failed").expect("her round-2 wake failed");
    let round = failed["round"].as_u64().unwrap();
    let next = libby.iter().find(|turn| turn["round"].as_u64() == Some(round + 1)).unwrap_or_else(|| panic!("woken again the next round: {}", run["turns"]));
    let stimulus = next["report"]["packet"]["stimulus"].as_str().unwrap();
    let said = stimulus.split("Said to ").nth(1).unwrap_or_default().split("Also in the room").next().unwrap_or_default();
    assert!(said.contains(X5_HEIMDALL), "Heimdall's line is said to her again: {stimulus}");
    let told = next["report"]["last_outcome"]["told"].as_array().unwrap();
    assert!(told[0].as_str().unwrap().contains("the turn broke off, not by"), "{told:?}");
    // K66: the failed call's 4096 output tokens are a call over three quarters of the cap, and only it is.
    assert_eq!((run["metrics"]["interpreter_calls"]["over_three_quarters_of_cap"].as_u64(), run["metrics"]["interpreter_calls"]["cap"].as_u64()), (Some(1), Some(4096)), "{}", run["metrics"]);
}

/// K65's control: on success the wake marks its room seen, and no later round lists the line again.
#[test]
fn k65_a_decided_wake_marks_its_room_seen() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&x5_plan(dir.path()), &x5_model(false));
    let libby = libby_turns(&run);
    let heard = libby.iter().find(|turn| turn["report"]["packet"]["stimulus"].as_str().is_some_and(|stimulus| stimulus.contains(X5_HEIMDALL))).expect("she heard Heimdall");
    assert_ne!(heard["outcome"], "failed");
    let round = heard["round"].as_u64().unwrap();
    for later in libby.iter().filter(|turn| turn["round"].as_u64() > Some(round)) {
        assert!(!later["report"]["packet"]["stimulus"].as_str().unwrap_or_default().contains(X5_HEIMDALL), "seen once: {later}");
    }
    // K69a: her welcome mentions no one, so the wake ends with Heimdall owed, and the run counts it.
    assert!(heard["report"]["renders"][0]["interpreter"]["unanswered"].as_array().unwrap().contains(&json!("@heimdall:gamecult.org")), "{heard}");
    assert!(run["metrics"]["addressed_unanswered"].as_u64() >= Some(1), "{}", run["metrics"]);
}

/// K65: a wake whose later step broke after a line went out (`broke_after`) still advances what she has seen: a decision
/// stands, and what went out answered what she read. His first segment says a line and reads; the continuation's
/// Interpreter call fails.
#[test]
fn k65_a_broken_later_step_still_marks_seen() {
    let dir = tempfile::tempdir().unwrap();
    cast(dir.path());
    let path = dir.path().join("plan.toml");
    std::fs::write(
        &path,
        format!(
            r##"rounds = 3
seed = 11
wake = {{ humans_pace = 4 }}
beat_s = 0
start = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
operators = ["@meta:gamecult.org"]
[[cast]]
id = "{TOBIAH}"
name = "Tobiah"
state = "tobiah.json"
[[cast.read]]
kind = "repo"
target = "GameCult/Lodur#12"
text = "SIM-READ: the knee bends first."
[[cast]]
id = "{LIBBY}"
name = "Libby"
state = "libby.json"
[[message]]
round = 1
from = "@meta:gamecult.org"
name = "Meta"
room = "#minds:gamecult.org"
says = "Tobiah, what changed in GameCult/Lodur#12?"
"##
        ),
    )
    .unwrap();
    let scripted = Scripted::new(|prompt| {
        if prompt.contains("SIM-READ") {
            "So the knee goes first.".into()
        } else if is_tobiah(prompt) {
            "<typed>Meta, looking now.</typed> I want to see what changed in GameCult/Lodur#12 today.".into()
        } else {
            "Quiet.".into()
        }
    })
    .interpreting(|prompt| {
        if !prompt.contains("Who he is:\nTobiah") {
            return crate::projection::harness::tests::drafted_lines(prompt);
        }
        let no_hold: Vec<&str> = prompt.lines().filter_map(|line| line.strip_prefix("- ")?.split_once(" (said to ")).map(|(id, _)| id).collect();
        let read = json!({ "kind": "repo", "target": "GameCult/Lodur#12", "quote": "I want to see what changed" });
        json!({ "say": [{ "draft": 1, "mentions": ["@meta:gamecult.org"], "in_reply_to": null, "holds": [], "clear_of": [], "promises": [] }], "gaps": [], "no_hold": no_hold, "no_answer": [], "read": read }).to_string()
    });
    struct BreaksLater<'a>(&'a Scripted);
    impl Model for BreaksLater<'_> {
        fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
            if prompt.starts_with(crate::projection::interpret::SPEECH_OPENING) && prompt.contains("Earlier in his moment") {
                return Err(Failed { reason: "the provider failed the call: Provider".into(), usage: None });
            }
            self.0.ask(request_id, model, prompt, schema)
        }
    }
    let (_, run) = run_plan(&path, &BreaksLater(&scripted));
    let tobiah: Vec<&Value> = run["turns"].as_array().unwrap().iter().filter(|turn| turn["persona"] == "Tobiah").collect();
    let first = tobiah.first().unwrap_or_else(|| panic!("{}", run["turns"]));
    assert!(first["report"]["renders"][0]["interpreter"].get("later_failed").is_some(), "the later step broke: {}", first["report"]["renders"][0]["interpreter"]);
    assert_ne!(first["outcome"], "failed", "{first}");
    assert!(run["transcript"].as_array().unwrap().iter().any(|line| line["from"] == TOBIAH && line["says"] == "Meta, looking now."), "the line went out");
    assert_eq!(tobiah.len(), 1, "seen: Meta's line wakes him no more: {}", run["turns"]);
}
