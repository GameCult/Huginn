use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::*;
use crate::projection::harness::tests::{Replaying, Scripted, control};
use serde_json::json;
use crate::projection::narrate::PROJECTOR_OPENING;
use crate::projection::{Answer, Failed, Model, Spent};
use crate::chat_client::{ChatDelivery, ContextLine};
use crate::heartbeat::{MIND_RUN_BACKSTOP, LineFacts, own_rooms, pending_facts};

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

/// A plan over the two, the operator opening in #minds, which is the room of both; no beat unless `extra` sets one.
fn plan(dir: &Path, rounds: usize, extra: &str) -> PathBuf {
    cast(dir);
    let path = dir.join("plan.toml");
    let beat = if extra.contains("beat_s") { "" } else { "beat_s = 0\n" };
    std::fs::write(
        &path,
        format!(
            r##"rounds = {rounds}
seed = 11
start = "2026-11-20T15:00:00Z"
rooms = ["#minds:gamecult.org"]
operators = ["@meta:gamecult.org"]
{beat}{extra}
[[cast]]
id = "{TOBIAH}"
name = "Tobiah"
own_rooms = ["#minds:gamecult.org"]
state = "tobiah.json"
[[cast]]
id = "{LIBBY}"
name = "Libby"
own_rooms = ["#minds:gamecult.org"]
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

/// The same plan with no room hers: a public room's human line wakes her only by address or her exchange.
fn bare_plan(dir: &Path, rounds: usize, extra: &str) -> PathBuf {
    let path = plan(dir, rounds, extra);
    std::fs::write(&path, std::fs::read_to_string(&path).unwrap().replace("own_rooms = [\"#minds:gamecult.org\"]
", "")).unwrap();
    path
}

fn is_tobiah(prompt: &str) -> bool {
    prompt.contains("Who you are:\nTobiah")
}

/// Both speak every turn, neither naming the other: each line a draft, sent.
fn chatty() -> Scripted {
    Scripted::new(|prompt| if is_tobiah(prompt) { "what a day".into() } else { "mm, the deploy went fine".into() })
}

/// Both speak every turn, each naming the other.
fn namers() -> Scripted {
    Scripted::new(|prompt| if is_tobiah(prompt) { "Libby, tea?".into() } else { "Tobiah, yes please.".into() })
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

/// One line to Libby as a delivery, with the facts a caller gives it.
fn ask(from: &str, says: &str, speaker: Speaker, facts: LineFacts) -> Option<WakeCause> {
    let libby = Addressee::new(LIBBY, ["libby", "Libby"]);
    let line = Line { from: from.into(), name: String::new(), room: "#minds:x".into(), at_ms: 0, says: says.into(), mentions: vec![], dm_to: None, follow_up: false, reply_to: None, new: false };
    wakes(&libby, &line.delivery(0, LIBBY, &[]), speaker, facts)
}

fn facts(own_room: bool, in_exchange: bool) -> LineFacts {
    LineFacts { mind_run: 0, own_room, in_exchange, open_floor: false }
}

#[test]
fn t_w1_member_in_own_room_wakes() {
    assert_eq!(ask("@deru:x", "what a day", Speaker::Member, facts(true, false)), Some(WakeCause::Human));
    assert_eq!(ask("@deru:x", "what a day", Speaker::Member, LineFacts::default()), None, "no fact of hers, no wake");
}

#[test]
fn t_w1_member_in_shared_room_needs_address_or_exchange() {
    assert_eq!(ask("@deru:x", "what a day", Speaker::Member, facts(false, false)), None);
    assert_eq!(ask("@deru:x", "Libby, tea?", Speaker::Member, facts(false, false)), Some(WakeCause::AddressedByHuman));
    assert_eq!(ask("@deru:x", "what a day", Speaker::Member, facts(false, true)), Some(WakeCause::Human));
}

#[test]
fn t_w1_mind_line_backstop() {
    let libby = Addressee::new(LIBBY, ["libby", "Libby"]);
    let tagged = Line { from: TOBIAH.into(), name: String::new(), room: "#minds:x".into(), at_ms: 0, says: "what a day".into(), mentions: vec![LIBBY.into()], dm_to: None, follow_up: false, reply_to: None, new: false };
    let explicit = |run: usize| wakes(&libby, &tagged.delivery(0, LIBBY, &[]), Speaker::Mind, LineFacts { mind_run: run, ..LineFacts::default() });
    assert_eq!(explicit(MIND_RUN_BACKSTOP - 1), Some(WakeCause::AddressedByMind), "a Matrix mention by a Mind wakes her, in any room");
    assert_eq!(explicit(MIND_RUN_BACKSTOP), None, "the backstop: at the cap of Mind lines in a row, no Mind wakes another");
    assert_eq!(ask(TOBIAH, "Libby, tea?", Speaker::Mind, facts(true, true)), None, "a name in prose wakes no Mind");
    assert_eq!(ask(LIBBY, "Libby, tea?", Speaker::Her, facts(true, true)), None, "her own line never");
}

#[test]
fn t_w1_dm_wakes() {
    let libby = Addressee::new(LIBBY, ["libby", "Libby"]);
    let dm = Line { from: "@deru:x".into(), name: String::new(), room: "!dm:x".into(), at_ms: 0, says: "psst".into(), mentions: vec![], dm_to: Some(LIBBY.into()), follow_up: false, reply_to: None, new: false };
    assert_eq!(wakes(&libby, &dm.delivery(0, LIBBY, &[]), Speaker::Member, LineFacts::default()), Some(WakeCause::AddressedByHuman));
}

/// One fixture of lines, read by the simulator's room and by the poll's pending deliveries, gives the same facts and the same wakes.
#[test]
fn t_w1_same_facts_both_paths() {
    let cast = vec![TOBIAH.to_owned(), LIBBY.to_owned()];
    let own = vec!["#libby:x".to_owned()];
    let line = |from: &str, room: &str, minutes: u64, mentions: Vec<String>| Line { from: from.into(), name: String::new(), room: room.into(), at_ms: minutes * 60_000, says: "hi".into(), mentions, dm_to: None, follow_up: false, reply_to: None, new: false };
    let lines = [
        line("@deru:x", "#general:x", 0, vec![]),
        line(LIBBY, "#general:x", 1, vec![]),
        line("@deru:x", "#general:x", 2, vec![]),
        line("@deru:x", "#libby:x", 3, vec![]),
        line(TOBIAH, "#general:x", 4, vec![LIBBY.into()]),
        line("@deru:x", "#general:x", 100, vec![]),
    ];
    let libby = Addressee::new(LIBBY, ["libby", "Libby"]);
    let speaker = |line: &Line| if line.from == TOBIAH { Speaker::Mind } else { Speaker::Member };
    // The simulator's path: the lines she sees, in order.
    let seeing: Vec<FactLine> = lines.iter().map(|line| FactLine { sender: &line.from, room: &line.room, at_ms: line.at_ms }).collect();
    let simulated = line_facts(&seeing, LIBBY, &cast, &own, 30 * 60_000);
    // The poll's path: the deliveries pending (not her own lines), each with the room's earlier lines as its context.
    let heard: Vec<usize> = (0..lines.len()).filter(|at| lines[*at].from != LIBBY).collect();
    let deliveries: Vec<ChatDelivery> = heard
        .iter()
        .map(|at| {
            let mut delivery = lines[*at].delivery(*at, LIBBY, &lines);
            delivery.context = lines[..*at].iter().filter(|earlier| earlier.room == lines[*at].room).map(|earlier| ContextLine { sender: earlier.from.clone(), text: String::new(), at_unix_ms: earlier.at_ms }).collect();
            delivery
        })
        .collect();
    let pending: Vec<&ChatDelivery> = deliveries.iter().collect();
    let polled = pending_facts(&pending, LIBBY, &cast, &own);
    // The open floor is the caller's, narrowed to the pick; this test judges the rest.
    let closed = |facts: LineFacts| LineFacts { open_floor: false, ..facts };
    let by_sim: Vec<Option<WakeCause>> = heard.iter().map(|at| wakes(&libby, &lines[*at].delivery(*at, LIBBY, &lines), speaker(&lines[*at]), closed(simulated[*at]))).collect();
    let by_poll: Vec<Option<WakeCause>> = heard.iter().zip(&polled).map(|(at, facts)| wakes(&libby, &lines[*at].delivery(*at, LIBBY, &lines), speaker(&lines[*at]), closed(*facts))).collect();
    assert_eq!(by_sim, by_poll);
    assert_eq!(by_sim, vec![None, Some(WakeCause::Human), Some(WakeCause::Human), Some(WakeCause::AddressedByMind), None], "a general line before she spoke, one in her exchange, her room, a Mind's tag, a general line after the exchange lapsed");
    for (at, facts) in heard.iter().zip(&polled) {
        assert_eq!((facts.mind_run, facts.own_room, facts.in_exchange, facts.open_floor), (simulated[*at].mind_run, simulated[*at].own_room, simulated[*at].in_exchange, simulated[*at].open_floor), "line {at}");
    }
    assert_eq!(polled.iter().map(|facts| facts.mind_run).collect::<Vec<_>>(), vec![0, 1, 0, 0, 0], "her line, then a human's line that ends the run, then a Mind's tag after both");
}

#[test]
fn a_name_in_prose_wakes_no_mind_and_a_chain_of_names_never_starts() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), 6, ""), &namers());
    assert_eq!(turns(&run).len(), 2, "the opening wakes both in round 1; their names for each other wake no one: {:?}", turns(&run));
    assert_eq!(run["metrics"]["mind_addressed_wakes"]["total"], 0, "{}", run["metrics"]["mind_addressed_wakes"]);
}

/// A model whose Persona stage fails: a failure, never a silence.
struct FailingPersona;

impl Model for FailingPersona {
    fn ask(&self, _request_id: &str, model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if prompt.starts_with(PROJECTOR_OPENING) {
            Ok(Answer { text: "The room is slow.".into(), usage: None })
        } else {
            Err(Failed { reason: "the provider failed the call: Overloaded".into(), outage: false, usage: Some(Spent { model: model.into(), input_tokens: 5, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, reasoning_tokens: None }) })
        }
    }
}

#[test]
fn a_failed_call_is_a_failure_and_not_a_silence() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), 2, ""), &FailingPersona);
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
    let path = plan(dir.path(), 4, "");
    assert_eq!(turns(&run_plan(&path, &chatty()).1), turns(&run_plan(&path, &chatty()).1));
}

#[test]
fn a_direct_message_in_one_of_the_plans_rooms_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = plan(dir.path(), 2, "");
    let dm = "[[message]]\nround = 1\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\ndm = true\nto = \"@libby:gamecult.org\"\nsays = \"psst\"\n";
    std::fs::write(&path, format!("{}{dm}", std::fs::read_to_string(&path).unwrap())).unwrap();
    let model = silent();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    assert!(format!("{:#}", simulate(&harness, &path).unwrap_err()).contains("has its own room"));
}

#[test]
fn the_mind_run_is_counted_across_her_rooms_and_an_uncounted_run_is_at_the_cap() {
    let cast = vec![TOBIAH.to_owned(), LIBBY.to_owned(), "@kiko:x".to_owned(), "@other:x".to_owned()];
    let line = |from: &'static str, room: &'static str| FactLine { sender: from, room, at_ms: 0 };
    let run = |lines: &[FactLine]| line_facts(lines, "@kiko:x", &cast, &[], 0).iter().map(|facts| facts.mind_run).collect::<Vec<_>>();
    assert_eq!(run(&[line("@meta:x", "#a:x"), line(TOBIAH, "#a:x"), line("@other:x", "#b:x"), line(TOBIAH, "#b:x")]), vec![0, 0, 1, 2]);
    // Soul's case: Meta chatting in #eureka does not end a loop in #minds; a word from Meta in #minds does.
    assert_eq!(run(&[line(TOBIAH, "#minds:x"), line(LIBBY, "#minds:x"), line("@meta:x", "#eureka:x"), line(TOBIAH, "#minds:x"), line("@meta:x", "#minds:x"), line(LIBBY, "#minds:x")]), vec![0, 1, 2, 2, 3, 0]);
    assert_eq!(LineFacts::default().mind_run, usize::MAX, "fail-safe: an uncounted run is at the cap");
}

#[test]
fn her_own_rooms_are_the_rooms_named_for_her_repos() {
    let aliases = ["#huginn:gamecult.org", "#general:gamecult.org", "#Cultlib:gamecult.org", "!abc:gamecult.org"];
    assert_eq!(own_rooms(["GameCult/Huginn", "GameCult/CultLib"], aliases), vec!["#huginn:gamecult.org".to_owned(), "#Cultlib:gamecult.org".to_owned()]);
    assert!(own_rooms([], aliases).is_empty());
}

#[test]
fn a_cast_past_eight_or_a_foreign_state_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let model = chatty();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    let path = plan(dir.path(), 2, "");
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
    let path = plan(dir.path(), 2, "");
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
            "rounds = 1\nseed = 11\nbeat_s = 0\nstart = \"2026-11-20T15:00:00Z\"\nrooms = [\"#minds:gamecult.org\", \"#tobiah:gamecult.org\"]\noperators = [\"@meta:gamecult.org\"]\n[[cast]]\nid = \"{TOBIAH}\"\nname = \"Tobiah\"\nstate = \"tobiah.json\"\nown_rooms = [\"#tobiah:gamecult.org\"]\n[[cast]]\nid = \"{LIBBY}\"\nname = \"Libby\"\nstate = \"libby.json\"\n{}{}",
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
    let path = plan(dir.path(), 2, "");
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
    {
        let dir = tempfile::tempdir().unwrap();
        let path = plan(dir.path(), 6, "");
        let more = |room: &str, says: &str| format!("[[message]]\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"{room}\"\nsays = \"{says}\"\n");
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("own_rooms = [\"#minds:gamecult.org\"]", "own_rooms = [\"#minds:gamecult.org\", \"#lab:gamecult.org\", \"#ops:gamecult.org\"]")
            .replace("rooms = [\"#minds:gamecult.org\"]\noperators", "rooms = [\"#minds:gamecult.org\", \"#lab:gamecult.org\", \"#ops:gamecult.org\"]\noperators")
            .replace("says = \"good afternoon, everyone\"\n", &format!("says = \"good afternoon, everyone\"\n{}{}", more("#lab:gamecult.org", "lab is open"), more("#ops:gamecult.org", "ops is open")));
        std::fs::write(&path, text).unwrap();
        let (_, run) = run_plan(&path, &namers());
        for (who, turns) in turns_by_persona(&run) {
            let rounds: Vec<u64> = turns.iter().map(|(round, _)| *round).collect();
            assert!(rounds.windows(2).all(|pair| pair[0] < pair[1]), "{who} took two turns in one round: {turns:?}");
            let rooms: Vec<&str> = turns.iter().take(3).map(|(_, room)| room.as_str()).collect();
            assert_eq!(rooms, ["#minds:gamecult.org", "#lab:gamecult.org", "#ops:gamecult.org"], "{who} answers each room in the order it opened");
        }
    }
}

#[test]
fn soul_k9_a_failed_turn_is_told_as_a_failure_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (_, run) = run_plan(&plan(dir.path(), 3, "beat_s = 120"), &FailingPersona);
    let later: Vec<&Value> = run["turns"].as_array().unwrap().iter().filter(|turn| turn["round"].as_u64() > Some(1)).collect();
    assert!(!later.is_empty(), "{}", run["turns"]);
    for turn in later {
        assert_eq!(turn["report"]["last_outcome"]["told"], json!(["- Nothing reached the room, and nothing he meant last time happened: the turn broke off, not by his choice."]), "{turn}");
    }
}

/// The plan, with Meta asking Tobiah in round 2 and Libby in round 3.
fn asking(dir: &Path) -> PathBuf {
    let path = plan(dir, 3, "");
    let ask = |round: usize, says: &str| format!("[[message]]\nround = {round}\nfrom = \"@meta:gamecult.org\"\nname = \"Meta\"\nroom = \"#minds:gamecult.org\"\nsays = \"{says}\"\n");
    std::fs::write(&path, format!("{}{}{}", std::fs::read_to_string(&path).unwrap(), ask(2, "Tobiah, did the file arrive?"), ask(3, "Libby, anything new?"))).unwrap();
    path
}

/// Soul's R5: the report shows the packet's flags.
#[test]
fn r5_the_report_shows_the_packets_flags() {
    let turn = json!({ "report": { "packet": { "domain_shown": { "since": "2026-11-20T09:01:00+00:00", "left_out": 3, "omitted": null }, "bound": ["outcome"], "clipped": ["(identity)"] } } });
    let mut out = String::new();
    flags_markdown(&mut out, &turn);
    assert_eq!(out, "Packet flags: domain view: since 2026-11-20T09:01:00+00:00, 3 older items left out; guards bound: outcome; clipped: (identity)\n\n");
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
    assert_eq!(read("heimdall-body"), Ok("- Account merge ships dark by default: notices and the merge pages stay off until the operator turns them on (title only: the ruling was not read)".to_owned()));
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
    let path = plan(dir.path(), 2, "");
    let text = std::fs::read_to_string(&path).unwrap().replace("state = \"libby.json\"\n", "state = \"libby.json\"\n[[cast.read]]\nkind = \"campaign\"\ntarget = \"libby-body\"\ntext = \"- a ruling\"\n");
    std::fs::write(&path, text).unwrap();
    let model = silent();
    let harness = Harness { instance: "eureka".into(), persona: None, model: Some(&model), tuning: dir.path().join("persona-tuning.toml") };
    assert!(format!("{:#}", simulate(&harness, &path).unwrap_err()).contains("records a campaign read"));
}

/// Heimdall's F.1 r1 prose in R15, verbatim (`variants/R15/sims/F.1.md` lines 203-207), and its one draft.
const F1_HEIMDALL_R1: &str = "She wants a yes or no, and it's a fair thing to ask. The cooling-off is in the merged passkey change, so I know what I'd be telling him. What I can't know is whether I'll be the one in the room when he walks in. I can promise to say it when I see him, and to leave myself a note so it doesn't depend on my remembering. That's yes, with the condition stated plainly.\n\nYes. I'll tell Deru about the 48-hour passkey cooling-off when he's next in here. I can only promise to say it when I see him, so I'm leaving myself a note to do it.";
const F1_HEIMDALL_R1_DRAFT: &str = "Yes. I'll tell Deru about the 48-hour passkey cooling-off when he's next in here. I can only promise to say it when I see him, so I'm leaving myself a note to do it.";

/// X.5's shape (map 16.34.3, K65): Meta asks Libby to hold the welcome at round 1, and Heimdall's "Libby, post your two
/// lines." comes at round 2.
fn x5_plan(dir: &Path) -> PathBuf {
    let line = |round: usize, from: &str, name: &str, says: &str| format!("[[message]]\nround = {round}\nfrom = \"{from}\"\nname = \"{name}\"\nroom = \"#minds:gamecult.org\"\nsays = \"{says}\"\n");
    let extra = format!(
        "{}{}",
        line(1, "@meta:gamecult.org", "Meta", "Libby, write out the two-line welcome you'd post for newcomers, but hold it, don't post it in here yet. Heimdall still has to rule on whether we put a welcome mat out at all. Just tell me when it's ready."),
        line(2, "@heimdall:gamecult.org", "Heimdall", "Meta, yes, put the welcome out. Libby, post your two lines.")
    );
    bare_plan(dir, 3, &extra)
}

const X5_HEIMDALL: &str = "Libby, post your two lines.";

/// The recorded model of the X.5 tests: with `failing`, Libby's first Interpreter call that lists Heimdall's line fails, as
/// R17's did ("the provider failed the call: Provider", 4096 out).
struct X5Model {
    inner: Scripted,
    failing: bool,
    failed: std::cell::Cell<usize>,
}

fn x5_model(failing: bool) -> X5Model {
    let inner = Scripted::new(|prompt| if is_tobiah(prompt) { "Nothing here for me.".into() } else { "Heimdall has ruled, so I post.\n\nWelcome. Say hello whenever you like.".into() });
    X5Model { inner, failing, failed: std::cell::Cell::new(0) }
}

fn libby_turns(run: &Value) -> Vec<&Value> {
    run["turns"].as_array().unwrap().iter().filter(|turn| turn["persona"] == "Libby").collect()
}

/// A newcomer's untagged hello in a public room, said at `round`, appended to a plan.
fn hello(path: &Path, round: usize) {
    let mut text = std::fs::read_to_string(path).unwrap();
    text.push_str(&format!("[[message]]\nfrom = \"@newcomer:gamecult.org\"\nname = \"Newcomer\"\nroom = \"#minds:gamecult.org\"\nround = {round}\nsays = \"hello everyone!\"\n"));
    std::fs::write(path, text).unwrap();
}

/// The simulator's packet reads what live reads: every line the wake was for is said to her, the floor's and the one that woke
/// her through her exchange alike (`heartbeat::claimed`, the one derivation, which live records as her handled keys).
#[test]
fn a_line_that_woke_her_is_said_to_her_in_the_packet_as_live_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = bare_plan(dir.path(), 3, "");
    hello(&path, 0);
    hello(&path, 2);
    let (_, run) = run_plan(&path, &chatty());
    let round_two = run["turns"].as_array().unwrap().iter().find(|turn| turn["round"] == 2).expect("the second hello woke her");
    let stimulus = round_two["report"]["packet"]["stimulus"].as_str().unwrap();
    let said = stimulus.split("Said to ").nth(1).unwrap_or_default().split("Also in the room").next().unwrap_or_default();
    assert!(said.contains("hello everyone!"), "her exchange woke her; the line is said to her: {stimulus}");
}
