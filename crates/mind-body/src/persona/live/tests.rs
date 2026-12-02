//! The pure parts of a wake's span: when it ends, and how long a line addressed to several Minds waits for her.

use chrono::TimeZone;

use super::*;
use crate::chat_client::Form;
use crate::projection::Failed;

fn at(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + secs, 0).unwrap()
}

/// A wake that opened at 0 and whose last turn ended at `last`, judged at `now`.
fn ends(last: Ended, spent: f64, ended_at: i64, now: i64) -> Option<End> {
    wake_end(&Span { opened: at(0), last_ended: at(ended_at) }, &last, spent, 0.0, at(now), &AgentTuning::default())
}

fn failed() -> Ended {
    Ended::Failed(Failed { reason: "refused".into(), outage: false, usage: None })
}

#[test]
fn a_wake_waiting_for_a_line_ends_idle_at_idle_s_after_her_last_turn() {
    assert_eq!(ends(Ended::EndTurn, 0.1, 100, 399), None);
    assert_eq!(ends(Ended::EndTurn, 0.1, 100, 400), Some(End::Idle), "idle_s is 300");
    // The window runs from her last turn's end, not from the wake's opening.
    assert_eq!(ends(Ended::EndTurn, 0.1, 1000, 1299), None);
    assert_eq!(ends(Ended::EndTurn, 0.1, 1000, 1300), Some(End::Idle));
}

#[test]
fn a_wake_open_span_s_ends_though_lines_keep_coming() {
    assert_eq!(ends(Ended::EndTurn, 0.1, 1799, 1799), None);
    assert_eq!(ends(Ended::EndTurn, 0.1, 1799, 1800), Some(End::Span), "span_s is 1800");
}

#[test]
fn a_wake_that_has_spent_its_cap_ends() {
    assert_eq!(ends(Ended::EndTurn, 0.99, 0, 10), None);
    assert_eq!(ends(Ended::EndTurn, 1.0, 0, 10), Some(End::Spend), "wake_usd is 1.00");
    assert_eq!(ends(Ended::Cap(Cap::WakeSpend), 0.1, 0, 10), Some(End::Spend), "a turn the wake cap stopped");
}

#[test]
fn a_turn_that_hit_the_day_cap_or_failed_ends_the_wake() {
    assert_eq!(ends(Ended::Cap(Cap::DaySpend), 0.1, 0, 10), Some(End::DayCap));
    assert_eq!(ends(failed(), 0.1, 0, 10), Some(End::Failed));
    // A turn a per-turn bound stopped is no reason to end the wake.
    assert_eq!(ends(Ended::Cap(Cap::ToolCalls), 0.1, 0, 10), None);
    assert_eq!(ends(Ended::Cap(Cap::ModelCalls), 0.1, 0, 10), None);
}

/// H1: the day's spend is read from her trace before each turn is judged, so a turn that completed and crossed the cap ends the wake.
#[test]
fn a_day_spent_to_its_cap_ends_the_wake_though_her_last_turn_ended_well() {
    let end = |day: f64| wake_end(&Span { opened: at(0), last_ended: at(0) }, &Ended::EndTurn, 0.1, day, at(10), &AgentTuning::default());
    assert_eq!(end(2.99), None);
    assert_eq!(end(3.0), Some(End::DayCap), "day_usd is 3.00");
}

#[test]
fn the_ends_are_judged_in_order() {
    // Everything true at once: failed, then the day cap, then the wake's spend, then the span, then idle.
    assert_eq!(ends(failed(), 5.0, 0, 5000), Some(End::Failed));
    assert_eq!(ends(Ended::Cap(Cap::DaySpend), 5.0, 0, 5000), Some(End::DayCap));
    assert_eq!(ends(Ended::EndTurn, 5.0, 0, 5000), Some(End::Spend));
    assert_eq!(ends(Ended::EndTurn, 0.1, 0, 5000), Some(End::Span));
    assert_eq!(ends(Ended::EndTurn, 0.1, 0, 1000), Some(End::Idle));
}

const ALL: [&str; 3] = ["@eureka:gamecult.org", "@libby:gamecult.org", "@kiko:gamecult.org"];

fn table() -> Vec<Addressee> {
    ALL.iter().map(|id| Addressee::new(id, [crate::address::localpart(id)])).collect()
}

fn said(event: &str, sender: &str, room: &str, direct: bool, mentions: &[&str], text: &str) -> ChatDelivery {
    ChatDelivery {
        seq: 1,
        room_alias: room.into(),
        room_id: room.into(),
        event_id: event.into(),
        sender: sender.into(),
        sender_display: String::new(),
        text: text.into(),
        at_unix_ms: 0,
        context: vec![],
        mentions: mentions.iter().map(|id| (*id).to_owned()).collect(),
        is_direct: direct,
        image: None,
        basis: None,
        form: Form::Message,
        reply_to: Default::default(),
    }
}

/// Each Mind's delay for one line from the operator tagging all three.
fn delays(event: &str) -> Vec<u64> {
    let line = said(event, "@meta:gamecult.org", "#minds:gamecult.org", false, &ALL, "all of you, a question");
    let table = table();
    table.iter().map(|own| stagger_ms(own, &table, &line)).collect()
}

/// The first experiment's stagger (`persona.rs` at `0fd1232^`): a line addressed to several Minds is taken by them one step apart, each at her rank.
#[test]
fn a_line_to_three_minds_is_taken_one_step_apart() {
    for event in ["$a", "$b", "$c", "$d", "$e"] {
        let mut ranks = delays(event);
        ranks.sort_unstable();
        assert_eq!(ranks, [0, 8000, 16000], "{event}: the first Mind takes it at once and the others 8 s per rank");
    }
}

#[test]
fn the_order_changes_from_event_to_event_so_nobody_is_always_last() {
    let last: BTreeSet<usize> = (0..40).map(|n| delays(&format!("$ev{n}")).iter().position(|delay| *delay == 16000).unwrap()).collect();
    assert_eq!(last.len(), 3, "each of the three is last for some event: {last:?}");
}

#[test]
fn the_sender_is_not_counted_and_a_direct_message_waits_for_no_one() {
    let table = table();
    // Libby tags Eureka and Kiko: two Minds, not three.
    let line = said("$x", ALL[1], "#minds:gamecult.org", false, &[ALL[0], ALL[2]], "you two");
    let mut ranks: Vec<u64> = [&table[0], &table[2]].iter().map(|own| stagger_ms(own, &table, &line)).collect();
    ranks.sort_unstable();
    assert_eq!(ranks, [0, 8000]);
    // A direct message is one Mind's alone.
    assert_eq!(stagger_ms(&table[0], &table, &said("$z", "@meta:gamecult.org", "!dm:gamecult.org", true, &[], "hello")), 0);
}

/// The first experiment ranked the Minds a line did not address after the addressed ones, so a line to one Mind sends the others behind her: the
/// addressed Mind takes it at once, and the two it did not name one and two steps after.
#[test]
fn the_minds_a_line_did_not_address_rank_after_the_addressed_ones() {
    let table = table();
    for event in ["$a", "$b", "$c", "$d", "$e", "$f"] {
        let line = said(event, "@meta:gamecult.org", "#minds:gamecult.org", false, &[ALL[0]], "just you, Eureka");
        let delays: Vec<u64> = table.iter().map(|own| stagger_ms(own, &table, &line)).collect();
        assert_eq!(delays[0], 0, "{event}: the Mind it names takes it at once");
        let mut behind = vec![delays[1], delays[2]];
        behind.sort_unstable();
        assert_eq!(behind, [8000, 16000], "{event}: the others follow her, one step apart");
    }
    // Two named: the unnamed third is one step behind them.
    let line = said("$g", "@meta:gamecult.org", "#minds:gamecult.org", false, &[ALL[0], ALL[1]], "you two");
    assert_eq!(stagger_ms(&table[2], &table, &line), 16000, "two addressed ahead of her");
}

#[test]
fn the_hash_is_fixed_so_every_process_computes_the_same_order() {
    assert_eq!(stagger_hash("@eureka:gamecult.org", "$e1"), stagger_hash("@eureka:gamecult.org", "$e1"));
    assert_ne!(stagger_hash("@eureka:gamecult.org", "$e1"), stagger_hash("@libby:gamecult.org", "$e1"));
    assert_ne!(stagger_hash("@eureka:gamecult.org", "$e1"), stagger_hash("@eureka:gamecult.org", "$e2"));
    assert_eq!(STAGGER_STEP_S, 8, "the step is the calibration the ruling names");
}
