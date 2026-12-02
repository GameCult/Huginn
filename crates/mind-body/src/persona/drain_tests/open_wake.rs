//! A wake that stays open (cut W2): its second and later turns, the end it comes to, and its close. One start, the fake clock, the scripted agent.

use super::*;

const EUREKA: &str = "@eureka:gamecult.org";
const MINDS: &str = "#minds:gamecult.org";

/// Her agent ends its turn at once.
fn done() -> std::result::Result<Stepped, Failed> {
    Ok(Stepped { items: vec![InputItem::AssistantText { text: "Done.".into() }], text: "Done.".into(), calls: vec![], stop: StopReason::EndTurn, usage: spent() })
}

/// Her agent runs `command` in her shell.
fn shells(id: &str, command: &str) -> std::result::Result<Stepped, Failed> {
    let call = ToolCall { call_id: id.into(), name: "shell".into(), arguments: json!({ "command": command }).to_string() };
    Ok(Stepped { items: vec![InputItem::ToolCall { call_id: call.call_id.clone(), name: call.name.clone(), arguments: call.arguments.clone() }], text: String::new(), calls: vec![call], stop: StopReason::ToolUse, usage: spent() })
}

/// A line that reaches the mouth by the time the fake clock reads `tick`.
fn arrives(rig: &Rig, tick: i64, line: ChatDelivery) {
    rig.arrivals.borrow_mut().push((tick, line));
}

/// A line of the operator's, `tick` seconds into the wake.
fn later(seq: u64, room: &str, tick: i64, text: &str) -> ChatDelivery {
    line_at(seq, room, META, text, BASE_MS + u64::try_from(tick).unwrap() * 1000)
}

fn answers(rig: &Rig, list: impl IntoIterator<Item = std::result::Result<Stepped, Failed>>) {
    rig.agent.answers.borrow_mut().extend(list);
}

fn tune(rig: &Rig, body: &str) {
    std::fs::write(rig.dir.path().join("persona-tuning.toml"), body).unwrap();
}

fn calls(rig: &Rig, stage: &str) -> usize {
    rig.log.all().iter().filter(|what| *what == stage).count()
}

fn at_of(row: &Value) -> DateTime<Utc> {
    row["at"].as_str().unwrap().parse().unwrap()
}

fn user_text(items: &[InputItem]) -> String {
    match items.last() {
        Some(InputItem::UserText { text }) => text.clone(),
        other => panic!("a turn's last item is its lines: {other:?}"),
    }
}

/// W2-I6, I7 and the turn itself: a second line a minute after the first is a second turn of the same wake, in the same agent conversation, with only the new
/// line as its input. The Projector and the Persona ran once, the Interpreter once over both turns' receipts, and each turn's lines were acked behind its own row.
#[test]
fn t_w2_a_second_line_is_a_second_turn_of_one_wake() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first line, are you there")]);
    answers(&rig, [shells("one", "ls /srv/one"), done(), shells("two", "ls /srv/two"), done()]);
    arrives(&rig, 60, later(2, &room(1), 60, "and a second line"));
    let model = Tally::default();
    assert_eq!(rig.run(model.clone()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::Idle), acked_through: Some(2) });
    assert_eq!((calls(&rig, "projector"), calls(&rig, "persona"), calls(&rig, "interpreter")), (1, 1, 2), "one Projector, one Persona, and the Interpreter's two halves once, over both turns");
    // The second turn's request carries the first turn's items as its prefix: one conversation.
    let seen = rig.agent.seen.borrow();
    assert_eq!(seen.len(), 4);
    let (first_end, second) = (&seen[1], &seen[2]);
    assert_eq!(second.len(), first_end.len() + 2, "the first turn's items, her closing words, then the new lines");
    assert!(first_end.iter().zip(second).all(|(before, now)| format!("{before:?}") == format!("{now:?}")), "{second:?}");
    let (opening, input) = (user_text(&seen[0]), user_text(second));
    assert!(opening.contains("What she lives now") && opening.contains("first line, are you there"), "{opening}");
    assert!(input.contains("and a second line") && !input.contains("first line") && !input.contains("What she lives now") && !input.contains("Her own inner voice"), "the second turn is the new lines alone: {input}");
    drop(seen);
    // Both turns' acts reach the one Interpreter pass.
    for prompt in model.0.borrow().iter().filter(|prompt| prompt.starts_with(INTERPRETER)) {
        let acts = prompt.split("\nACTS\n").nth(1).unwrap_or_else(|| panic!("no ACTS section: {prompt}")).split("NARRATION").next().unwrap();
        assert!(acts.contains("\"ls /srv/one\"") && acts.contains("\"ls /srv/two\""), "{acts}");
    }
    let turns = rig.turns();
    assert_eq!(turns.iter().map(|turn| (turn["turn"].clone(), turn["held"].clone())).collect::<Vec<_>>(), [(json!(1), json!(["$e1"])), (json!(2), json!(["$e2"]))]);
    let records = rig.records();
    assert_eq!((records.len(), records[0]["turns"].clone(), records[0]["ended"].clone(), records[0]["status"].clone(), records[0]["held"].clone()), (1, json!(2), json!("idle"), json!("completed"), json!([])));
    assert_eq!(rig.acks(), [1, 2], "each turn's lines are acked behind its own row");
    let ids: Vec<String> = rig.all_records().iter().filter(|row| row["agent"] == "call").map(|row| row["call"].as_str().unwrap().to_owned()).collect();
    assert!(ids.iter().any(|id| id.contains("-t2-m")) && ids.iter().collect::<std::collections::BTreeSet<_>>().len() == ids.len(), "no two model calls of the wake share a request id: {ids:?}");
}

/// W2-I7: the Interpreter runs once at the close, not once per turn: three turns still make its two halves, and its receipt and the put are one each.
#[test]
fn t_w2_the_interpreter_runs_once_at_close_over_all_turns() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    arrives(&rig, 100, later(2, &room(1), 100, "second"));
    arrives(&rig, 250, later(3, &room(1), 250, "third"));
    assert_eq!(rig.run(Interprets(MOVES)), Outcome::Drained { wakes: 1, turns: 3, ended: Some(End::Idle), acked_through: Some(3) });
    assert_eq!(calls(&rig, "interpreter"), 2, "two halves, once");
    assert_eq!((rig.store.puts.borrow().len(), rows(&rig.all_records(), "interpreter").len()), (1, 1));
    let log = rig.log.all();
    let last_turn = log.iter().rposition(|what| what == "row:turn").unwrap();
    assert!(log.iter().position(|what| what == "interpreter").unwrap() > last_turn, "after the last turn, not between turns: {log:?}");
}

/// W2-I6: no Projector and no Persona call for a line that arrives in an open wake, however many turns follow.
#[test]
fn t_w2_the_projector_and_the_persona_do_not_rerun_for_a_line_in_an_open_wake() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    for (n, tick) in [(2, 80), (3, 160), (4, 240)] {
        arrives(&rig, tick, later(n, &room(1), tick, &format!("line {n}")));
    }
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 4, ended: Some(End::Idle), acked_through: Some(4) });
    assert_eq!((calls(&rig, "projector"), calls(&rig, "persona"), calls(&rig, "agent")), (1, 1, 4));
}

/// The idle window: no line after her turn, so the wake waits idle_s, polling every 5 s, and closes `ended: idle`.
#[test]
fn t_w2_a_wake_with_no_new_line_closes_idle_after_idle_s_of_five_second_polls() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(1) });
    let (turn, wake) = (at_of(&rig.turns()[0]), at_of(&rig.records()[0]));
    let waited = (wake - turn).num_seconds();
    assert!((300..330).contains(&waited), "the close came {waited} s after her turn");
    let pauses = rig.pauses.borrow();
    assert!(pauses.len() > 20 && pauses.iter().all(|wait| wait.as_secs() == 5), "{pauses:?}");
}

/// The span: a line every minute keeps the wake open until span_s, and no longer.
#[test]
fn t_w2_a_wake_open_span_s_closes_though_lines_keep_coming() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    tune(&rig, "[agent]\nspan_s = 300\nidle_s = 120\n");
    for n in 0..40 {
        arrives(&rig, 40 + 40 * n, later(2 + n as u64, &room(1), 40 + 40 * n, &format!("line {n}")));
    }
    let Outcome::Drained { turns, ended, .. } = rig.run(Tally::default()) else { panic!("drained") };
    assert_eq!(ended, Some(End::Span));
    assert!((4..=9).contains(&turns), "{turns} turns");
    let (first, wake) = (at_of(&rig.turns()[0]), at_of(&rig.records()[0]));
    let open = (wake - first).num_seconds();
    assert!((250..330).contains(&open), "the wake closed {open} s after its first turn");
    assert!(!rig.arrivals.borrow().is_empty(), "lines that came after the span were never read by this wake");
    assert_eq!(rig.records()[0]["ended"], "span");
}

/// A line that wakes her nothing: another room's member line starts no turn, and a notice in the wake's room is held by the wake record, which
/// decides it, and acked behind it.
#[test]
fn t_w2_a_line_that_wakes_nothing_starts_no_turn_and_the_wake_record_holds_it_if_it_is_in_the_wakes_rooms() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    arrives(&rig, 40, line_at(2, MINDS, ANN, "status: green", BASE_MS + 40_000));
    let mut notice = later(3, &room(1), 80, "a notice");
    notice.form = Form::Notice;
    arrives(&rig, 80, notice);
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(3) });
    assert_eq!(rig.agent.seen.borrow().len(), 1, "her agent took the one turn");
    let records = rig.records();
    assert_eq!(records[0]["held"], json!(["$e3"]), "the notice, in the wake's room, and no other room's line");
    assert!(decided(&rig.trace.records().unwrap()).contains("$e3"));
}

/// The backstop: Minds tagging her in a row wake her only while fewer than MIND_RUN_BACKSTOP lines of the run came before; the pool of lines the wake
/// has seen is what the run is counted over, whatever was acked, so a chain does not restart at each ack.
#[test]
fn t_w2_minds_tagging_her_in_a_row_stop_waking_her_at_the_backstop() {
    let tagged = |seq: u64, tick: i64| ChatDelivery { mentions: vec![EUREKA.into()], ..line_at(seq, MINDS, LIBBY, &format!("libby says {seq}"), BASE_MS + u64::try_from(tick).unwrap() * 1000) };
    let rig = Rig::new(vec![tagged(1, 0)]);
    for seq in 2..=6 {
        arrives(&rig, 100 * (seq as i64 - 1), tagged(seq, 100 * (seq as i64 - 1)));
    }
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 4, ended: Some(End::Idle), acked_through: Some(6) }, "four Mind lines wake her, the fifth and sixth do not");
    let seen: String = rig.agent.seen.borrow().iter().flatten().map(|item| format!("{item:?}")).collect();
    assert!(seen.contains("libby says 4") && !seen.contains("libby says 5") && !seen.contains("libby says 6"), "the lines past the backstop are not shown to her agent");
    assert_eq!(rig.records()[0]["held"], json!(["$e5", "$e6"]), "they woke nothing, and are in the wake's room: the wake record holds them");
}

/// (b) of W1: the mouth refuses a say whose basis is not the newest event of the room, so each line a turn shows must be shown to the mouth. A say after an
/// in-wake line is sent against that line.
#[test]
fn t_w2_a_say_after_an_in_wake_line_is_sent_against_that_line() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    rig.mouth.strict.set(true);
    answers(&rig, [says(&room(1), "first answer"), done(), says(&room(1), "second answer"), done()]);
    arrives(&rig, 60, later(2, &room(1), 60, "second"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::Idle), acked_through: Some(2) });
    let sent = rig.mouth.sent.borrow();
    assert_eq!(sent.iter().map(|request| request.text.as_str()).collect::<Vec<_>>(), ["first answer", "second answer"], "the second say was not refused RoomMoved");
    assert_eq!(sent[1].basis.as_ref().and_then(|basis| basis.seen_event_id.as_deref()), Some("$e2"));
}

/// W1 (a) and a turn 2 failure that is no outage: the strike is on turn 2's row, on turn 2's oldest waking line, once; the wake record is completed, the
/// Interpreter ran over turn 1, and the line is woken for again by the next start.
#[test]
fn t_w2_a_failed_second_turn_strikes_its_line_on_its_own_row_and_the_wake_still_closes_completed() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    answers(&rig, [shells("one", "ls /srv/one"), done(), Err(Failed { reason: "the agent's turn ended early: Refusal".into(), outage: false, usage: None })]);
    arrives(&rig, 60, later(2, &room(1), 60, "the line the model refuses"));
    let model = Tally::default();
    assert_eq!(rig.run(model.clone()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::Failed), acked_through: Some(1) });
    let turns = rig.turns();
    assert_eq!((turns[1]["status"].as_str(), turns[1]["strike"].clone()), (Some("failed"), json!("$e2")));
    assert_eq!(rig.all_records().iter().filter(|row| row.get("strike").is_some()).count(), 1, "struck once, on the turn's row, not again on the wake record");
    let wake = &rig.records()[0];
    assert_eq!((wake["status"].as_str(), wake["ended"].as_str(), wake.get("failed").is_none(), wake["held"].clone()), (Some("completed"), Some("failed"), true, json!([])));
    assert_eq!(calls(&rig, "interpreter"), 2, "the Interpreter ran, over turn 1");
    assert!(model.0.borrow().iter().filter(|prompt| prompt.starts_with(INTERPRETER)).all(|prompt| prompt.contains("\"ls /srv/one\"")));
    assert!(!decided(&rig.trace.records().unwrap()).contains("$e2"), "a failed turn decides nothing");
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(2) }, "the next start answers the line");
}

/// An outage in turn 2 strikes nothing.
#[test]
fn t_w2_an_outage_in_a_second_turn_strikes_nothing() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    answers(&rig, [done(), Err(Failed { reason: OUTAGE.into(), outage: true, usage: None })]);
    arrives(&rig, 60, later(2, &room(1), 60, "second"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::Failed), acked_through: Some(1) });
    assert!(rig.all_records().iter().all(|row| row.get("strike").is_none()));
    assert_eq!(rig.turns()[1]["outage"], true);
}

/// The wake's own spend cap: the turns' spend is summed, and the wake closes `spend` when it reaches wake_usd.
#[test]
fn t_w2_a_wake_closes_when_its_turns_have_spent_the_wake_cap() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    // One turn here is about $0.0003 a call.
    tune(&rig, "[agent]\nwake_usd = 0.0005\n");
    answers(&rig, [shells("one", "ls /srv/one")]);
    arrives(&rig, 60, later(2, &room(1), 60, "second"));
    let Outcome::Drained { ended, .. } = rig.run(Tally::default()) else { panic!("drained") };
    assert_eq!(ended, Some(End::Spend));
    assert_eq!(rig.records()[0]["ended"], "spend");
}

/// The day cap, reached in a later turn, ends the wake, and the next start is held.
#[test]
fn t_w2_the_day_cap_reached_mid_wake_ends_it_and_the_next_start_is_held() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    tune(&rig, "[agent]\nday_usd = 1.0\nwake_usd = 0.5\n");
    // The day has spent $0.9995 of its $1.00, and a call costs $0.0003: turn 1 fits, turn 2's second call does not.
    let usage = json!(Spent { input_tokens: 499_750, output_tokens: 0, ..spent() });
    let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap().to_rfc3339();
    rig.trace.rows.borrow_mut().push(("seed-g0".into(), json!({ "agent": "call", "at": at, "usage": usage, "seq": 0 })));
    answers(&rig, [done(), says(&room(1), "second answer")]);
    arrives(&rig, 60, later(2, &room(1), 60, "second"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::DayCap), acked_through: Some(2) });
    assert_eq!(rig.records()[0]["ended"], "day_cap");
    rig.mouth.held.borrow_mut().push(line(3, &room(1), META, "third"));
    assert!(matches!(rig.run(Tally::default()), Outcome::Held { .. }), "the day is spent: the next start holds her");
}

/// A failed read of the mouth is a skipped poll; three in a row end the wake as an outage, which strikes nothing.
#[test]
fn t_w2_failed_mouth_reads_skip_polls_and_three_in_a_row_end_the_wake() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    rig.mouth.pending_fails.set(2);
    arrives(&rig, 60, later(2, &room(1), 60, "second"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::Idle), acked_through: Some(2) }, "two failed reads cost two polls, and nothing else");

    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    rig.mouth.pending_fails.set(3);
    arrives(&rig, 60, later(2, &room(1), 60, "second"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Failed), acked_through: Some(1) });
    assert_eq!(rig.records()[0]["status"], "completed");
    assert!(rig.all_records().iter().all(|row| row.get("strike").is_none() && row.get("failed").is_none()));
    assert!(calls(&rig, "interpreter") == 2, "the turn that ran still closes with its Interpreter");
}

/// The first event whose hash ranks her `rank`th of the two Minds a line tags.
fn event_ranking_her(rank: u64) -> String {
    let table: Vec<Addressee> = [EUREKA, LIBBY].iter().map(|id| Addressee::new(id, [crate::address::localpart(id)])).collect();
    (0..2000)
        .map(|n| format!("$tag{n}"))
        .find(|event| crate::persona::live::stagger_ms(&table[0], &table, &ChatDelivery { event_id: event.clone(), mentions: vec![EUREKA.into(), LIBBY.into()], ..line(1, MINDS, META, "both of you") }) == rank * 8000)
        .expect("among 2000 events one ranks her so")
}

/// A line to both of two Minds, in a public room: the operator's, tagging both.
fn to_both(seq: u64, event: &str, tick: i64) -> ChatDelivery {
    ChatDelivery { event_id: event.into(), mentions: vec![EUREKA.into(), LIBBY.into()], ..line_at(seq, MINDS, META, "both of you, a question", BASE_MS + u64::try_from(tick).unwrap() * 1000) }
}

/// The first experiment's stagger, in the span: a line that tags two Minds is taken by the one ranked second a step (8 s) after the one ranked first, and
/// a Mind ranked first takes it at once.
#[test]
fn t_w2_a_line_to_several_awake_minds_is_taken_after_her_rank() {
    let first_turn_two = |rank: u64| {
        let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
        arrives(&rig, 60, to_both(2, &event_ranking_her(rank), 60));
        rig.run(Tally::default());
        assert_eq!(rig.turns().len(), 2, "rank {rank}");
        at_of(&rig.turns()[1])
    };
    let (at_once, after_a_step) = (first_turn_two(0), first_turn_two(1));
    let delay = (after_a_step - at_once).num_seconds();
    assert!((8..20).contains(&delay), "the second-ranked Mind took the line {delay} s after the first-ranked one would have");
}

/// The first experiment's stagger, at the open: a start woken by a line tagging two Minds waits her rank, then reads the mouth afresh, so a line that
/// arrived while she waited is in her first turn.
#[test]
fn t_w2_the_open_waits_her_rank_and_reads_the_mouth_afresh() {
    let ranked_second = event_ranking_her(1);
    let rig = Rig::new(vec![to_both(1, &ranked_second, 0)]);
    arrives(&rig, 4, later(2, MINDS, 4, "and one more thing while you wait"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::Idle), acked_through: Some(2) });
    assert_eq!(rig.pauses.borrow().first().copied(), Some(std::time::Duration::from_secs(8)), "one step for rank one");
    assert_eq!(rig.turns()[0]["held"], json!([ranked_second, "$e2"]), "the line that came in the wait is in the first turn");
    assert_eq!(calls(&rig, "projector"), 1, "the wait reran no organ");

    let rig = Rig::new(vec![to_both(1, &event_ranking_her(0), 0)]);
    rig.run(Tally::default());
    assert_eq!(rig.pauses.borrow().first().copied(), Some(std::time::Duration::from_secs(5)), "ranked first: no wait before the wake, only the span's polls");
}
