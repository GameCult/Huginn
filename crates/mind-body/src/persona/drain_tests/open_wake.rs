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
    let total = crate::heartbeat::MIND_RUN_BACKSTOP as u64 + 2;
    let tagged = |seq: u64, tick: i64| ChatDelivery { mentions: vec![EUREKA.into()], ..line_at(seq, MINDS, LIBBY, &format!("libby says {seq}"), BASE_MS + u64::try_from(tick).unwrap() * 1000) };
    let rig = Rig::new(vec![tagged(1, 0)]);
    for seq in 2..=total {
        arrives(&rig, 30 * (seq as i64 - 1), tagged(seq, 30 * (seq as i64 - 1)));
    }
    assert_eq!(
        rig.run(Tally::default()),
        Outcome::Drained { wakes: 1, turns: crate::heartbeat::MIND_RUN_BACKSTOP, ended: Some(End::Idle), acked_through: Some(total) },
        "MIND_RUN_BACKSTOP Mind lines wake her, the lines past the backstop do not"
    );
    let seen: String = rig.agent.seen.borrow().iter().flatten().map(|item| format!("{item:?}")).collect();
    let cap = crate::heartbeat::MIND_RUN_BACKSTOP;
    assert!(seen.contains(&format!("libby says {cap}")) && !seen.contains(&format!("libby says {}", cap + 1)) && !seen.contains(&format!("libby says {}", cap + 2)), "the lines past the backstop are not shown to her agent");
    assert_eq!(rig.records()[0]["held"], json!([format!("$e{}", cap + 1), format!("$e{}", cap + 2)]), "they woke nothing, and are in the wake's room: the wake record holds them");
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

// ---------------------------------------------------------------------------------------------
// Soul's hold on 9187ee0.

/// H1, Soul's probe: a turn that completed and crossed the day's cap ends the wake. The line that arrived after it is never taken, so it is neither shown
/// to her agent nor decided nor acked, nor told to the Interpreter as heard, and the next start (held) leaves it for the day that follows.
#[test]
fn t_h1_a_day_cap_crossed_by_a_completed_turn_ends_the_wake_before_the_next_line_is_taken() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    tune(&rig, "[agent]\nday_usd = 1.0\nwake_usd = 0.5\n");
    // $0.9999 of the day is spent: turn 1's one call, $0.0003, crosses the cap, and the turn still completes.
    let usage = json!(Spent { input_tokens: 499_950, output_tokens: 0, ..spent() });
    let at = Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap().to_rfc3339();
    rig.trace.rows.borrow_mut().push(("seed-g0".into(), json!({ "agent": "call", "at": at, "usage": usage, "seq": 0 })));
    answers(&rig, [done(), done()]);
    arrives(&rig, 60, later(2, &room(1), 60, "second, never shown"));
    let model = Tally::default();
    assert_eq!(rig.run(model.clone()), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::DayCap), acked_through: Some(1) });
    assert_eq!(rig.agent.seen.borrow().len(), 1, "her agent was called for turn 1 alone");
    assert!(!rig.agent.seen.borrow().iter().any(|items| format!("{items:?}").contains("never shown")));
    assert!(!decided(&rig.trace.records().unwrap()).contains("$e2"), "the line was shown to no one, so nothing decided it");
    assert!(model.0.borrow().iter().filter(|prompt| prompt.starts_with(INTERPRETER)).all(|prompt| !prompt.contains("never shown")));
    assert_eq!(rig.turns().len(), 1);
}

/// H1's second half: a turn that made no model call (the cap crossed between the wake's judgement and the turn) holds no line and decides nothing: its
/// row holds none, its line is not acked, and the wake closes `day_cap` with the turns before it.
#[test]
fn t_h1_a_turn_that_made_no_model_call_holds_no_line_and_decides_nothing() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    tune(&rig, "[agent]\nday_usd = 1.0\nwake_usd = 0.5\n");
    rig.crossing.set(true);
    answers(&rig, [done(), done()]);
    arrives(&rig, 60, later(2, &room(1), 60, "second, never shown"));
    assert_eq!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 2, ended: Some(End::DayCap), acked_through: Some(1) });
    let turn = &rig.turns()[1];
    assert_eq!((turn["model_calls"].clone(), turn["held"].clone(), turn["status"].as_str()), (json!(0), json!([]), Some("capped")), "{turn}");
    assert!(!decided(&rig.trace.records().unwrap()).contains("$e2"));
    assert_eq!(rig.agent.seen.borrow().len(), 1, "no call reached her agent's model for it");
    assert_eq!(rig.records()[0]["status"], "completed", "turn 1 completed, and the Interpreter ran over it");
    assert_eq!(calls(&rig, "interpreter"), 2);
}

/// The same race at her first turn: nothing was shown, so the wake fails as an outage, strikes nothing, and decides nothing.
#[test]
fn t_h1_a_first_turn_that_made_no_model_call_fails_the_wake_as_an_outage() {
    struct Spends(Rc<MemTrace>, Tally);
    impl Model for Spends {
        fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
            if !prompt.starts_with("You are a private Projector.") && !prompt.starts_with(INTERPRETER) {
                self.0.rows.borrow_mut().push(crossing_row());
            }
            self.1.ask(request_id, model, prompt, schema)
        }
    }
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    tune(&rig, "[agent]\nday_usd = 1.0\nwake_usd = 0.5\n");
    assert_eq!(rig.run(Spends(rig.trace.clone(), Tally::default())), Outcome::Drained { wakes: 1, turns: 1, ended: Some(End::DayCap), acked_through: None });
    assert_eq!(rig.turns()[0]["held"], json!([]));
    assert!(!decided(&rig.trace.records().unwrap()).contains("$e1"));
    assert!(rig.all_records().iter().all(|row| row.get("strike").is_none()) && rig.records()[0]["outage"] == true);
    assert_eq!(rig.agent.seen.borrow().len(), 0);
}

/// M3, the ack's guard: a line that wakes her in a room the wake has not joined holds the ack behind it until a turn takes it, wherever the wake ended. The
/// line is held back by its stagger and the wake is made to end at every moment around it; whenever the wake ended with the line untaken, nothing past it
/// was acked and it is still in the mouth.
#[test]
fn t_m3_a_waking_line_no_turn_took_holds_the_ack_behind_it_wherever_the_wake_ends() {
    let event = event_ranking_her(1);
    let mut left_untaken = 0;
    for tick in 8..90 {
        let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
        tune(&rig, "[agent]\nidle_s = 30\nspan_s = 60\n");
        let side = ChatDelivery { room_alias: "#side:gamecult.org".into(), room_id: "#side:gamecult.org".into(), ..to_both(2, &event, tick) };
        let mut notice = later(3, &room(1), tick, "a notice");
        notice.form = Form::Notice;
        arrives(&rig, tick, side);
        arrives(&rig, tick, notice);
        rig.run(Tally::default());
        let taken = decided(&rig.trace.records().unwrap()).contains(event.as_str());
        if !taken && rig.mouth.held.borrow().iter().any(|held| held.event_id == event) {
            left_untaken += 1;
            assert!(rig.acks().iter().all(|seq| *seq < 2), "tick {tick}: the ack passed a waking line no turn took: {:?}", rig.acks());
        }
        if !rig.mouth.held.borrow().iter().any(|held| held.event_id == event) && !taken {
            assert!(rig.arrivals.borrow().iter().any(|(_, held)| held.event_id == event) || rig.acks().iter().all(|seq| *seq < 2), "tick {tick}: the line was acked undecided");
        }
    }
    assert!(left_untaken > 0, "the sweep never ended a wake with the line read and untaken: it proves nothing");
}

/// M3, the trailing list's guard: the wake record holds the quiet lines of the wake's rooms and never a line that wakes her. A line that tags two Minds
/// and waits out its stagger is in a joined room; if the wake ends before it is taken, the record must not decide it unshown.
#[test]
fn t_m3_the_wake_record_never_decides_a_waking_line_it_did_not_show() {
    let event = event_ranking_her(1);
    let mut left_untaken = 0;
    for tick in 8..90 {
        let tagged_her = ChatDelivery { mentions: vec![EUREKA.into()], ..line_at(1, MINDS, META, "hello Eureka", BASE_MS - 100_000) };
        let rig = Rig::new(vec![tagged_her]);
        tune(&rig, "[agent]\nidle_s = 30\nspan_s = 60\n");
        arrives(&rig, tick, to_both(2, &event, tick));
        rig.run(Tally::default());
        let decided_it = decided(&rig.trace.records().unwrap()).contains(event.as_str());
        let shown = rig.agent.seen.borrow().iter().any(|items| format!("{items:?}").contains("both of you"));
        assert!(!decided_it || shown, "tick {tick}: the line was decided and never shown to her agent");
        left_untaken += usize::from(!decided_it && rig.mouth.held.borrow().iter().any(|held| held.event_id == event));
    }
    assert!(left_untaken > 0, "the sweep never ended a wake with the line read and untaken: it proves nothing");
}

/// M3, the open's guard: a quiet line the open had and no turn showed (the page had no room for it) is not the close's to decide. It stays undecided,
/// and the ack stops below it.
#[test]
fn t_m3_a_quiet_line_the_open_had_and_no_turn_showed_stays_undecided_at_close() {
    let mut lines = vec![line(1, &room(1), META, "hello")];
    lines.extend((2..=61).map(|seq| line_at(seq, MINDS, ANN, &format!("line {seq} of a long talk in the room, said at some length so that the page fills"), BASE_MS - 110_000 + seq * 100)));
    lines.push(ChatDelivery { mentions: vec![EUREKA.into()], ..line_at(62, MINDS, META, "Eureka, what do you make of it", BASE_MS - 40_000) });
    let rig = Rig::new(lines);
    assert!(matches!(rig.run(Tally::default()), Outcome::Drained { wakes: 1, turns: 1, .. }));
    let held: Vec<String> = rig.turns()[0]["held"].as_array().unwrap().iter().map(|event| event.as_str().unwrap().to_owned()).collect();
    let unshown: Vec<u64> = (2..=61).filter(|seq| !held.contains(&format!("$e{seq}"))).collect();
    assert!(!unshown.is_empty() && held.contains(&"$e62".to_owned()), "the page left some of the quiet lines out: {held:?}");
    let done = decided(&rig.trace.records().unwrap()).into_iter().map(str::to_owned).collect::<Vec<_>>();
    assert!(unshown.iter().all(|seq| !done.contains(&format!("$e{seq}"))), "a line no one was shown is not decided by the wake record: {done:?}");
    assert!(rig.acks().iter().all(|seq| *seq < unshown[0]), "and the ack stops below the first of them: {:?}", rig.acks());
    assert_eq!(rig.records()[0]["held"], json!([]));
}

/// M1: a session that starts fresh at turn 2 is told what the wake already did, her own say among it, so she does not say it again. The session is
/// discarded as too long between the turns.
#[test]
fn t_m1_a_session_reseeded_at_turn_two_carries_turn_ones_say_and_acts() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    tune(&rig, "[agent]\nmax_session_tokens = 50\n");
    answers(&rig, [says(&room(1), "I will be there at noon"), shells("one", "ls /srv/one"), done(), done()]);
    arrives(&rig, 60, later(2, &room(1), 60, "and the second line"));
    rig.run(Tally::default());
    let seen = rig.agent.seen.borrow();
    let turn_two = seen.iter().find(|items| items.len() == 1 && format!("{items:?}").contains("and the second line")).expect("turn 2 began a fresh session");
    let text = user_text(turn_two);
    assert!(text.contains("I will be there at noon") && text.contains("ls /srv/one"), "turn 1's say and acts are in the reseed: {text}");
    assert!(text.contains("What she lives now") && text.contains("and the second line"), "with the wake's opening, and the new line: {text}");
    assert!(text.find("I will be there at noon").unwrap() < text.find("and the second line").unwrap(), "what was done comes before the lines");
    assert!(rig.all_records().iter().any(|row| row["agent"] == "session_discarded" && row["why"] == "too_long"));
}

/// A kept session is not told what it already has.
#[test]
fn t_m1_a_kept_session_is_not_told_the_wake_again() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first")]);
    answers(&rig, [says(&room(1), "I will be there at noon"), done(), done()]);
    arrives(&rig, 60, later(2, &room(1), 60, "and the second line"));
    rig.run(Tally::default());
    let seen = rig.agent.seen.borrow();
    assert!(!user_text(&seen[2]).contains("I will be there at noon") && !user_text(&seen[2]).contains("already done"));
}
