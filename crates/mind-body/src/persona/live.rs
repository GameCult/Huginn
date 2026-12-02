//! The live span of a wake (`docs/persona-wake-span-map.md`, cut W2): what the drain decides after her first turn, while the wake is open.
//!
//! A wake is one start of `mind-persona@<instance>`. After a turn the process polls the mouth every `POLL_S` seconds. A line that wakes her
//! by the heartbeat's own rule (`Hearing::waking`, which the open uses too) starts the next turn in the same agent conversation, with only the
//! new lines as its input. The wake ends by one pure function, `wake_end`, and by nothing else.
//!
//! What this gives up: a line after the first is answered on the inner voice the wake opened with, and her state moves only when the
//! wake closes.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use super::{Config, STRIKES, speaker, strikes};
use crate::address::{Addressee, addresses, is_for};
use crate::chat_client::ChatDelivery;
use crate::heartbeat::{pending_facts, wakes};
use crate::projection::AgentTuning;
use crate::projection::agent::{Cap, Ended};

/// How often an open wake reads the mouth, in seconds: the first experiment's `PERSONA_POLL_S`.
pub(crate) const POLL_S: u64 = 5;
/// How many mouth reads in a row may fail before the wake ends. One failed read is a skipped poll.
pub(crate) const MOUTH_FAILS_MAX: u32 = 3;
/// A line is taken this many seconds per rank after the first Mind addressed (`stagger_ms`), the first experiment's `STAGGER_STEP_S`: calibration,
/// about the time a Mind takes to answer (7 to 13 s observed on 2026-11-03).
pub(crate) const STAGGER_STEP_S: u64 = 8;

/// Why a wake ended: the first of these that holds, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// A turn failed, or the wake could not read the mouth or her trace.
    Failed,
    /// The day's cap is reached: her trace holds the day's spend at it, or a turn stopped at it.
    DayCap,
    /// This wake's spend reached `agent.wake_usd`.
    Spend,
    /// The wake has been open `agent.span_s`.
    Span,
    /// No turn has started for `agent.idle_s` since her last ended.
    Idle,
}

impl End {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::DayCap => "day_cap",
            Self::Spend => "spend",
            Self::Span => "span",
            Self::Idle => "idle",
        }
    }
}

impl std::fmt::Display for End {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Where a wake stands in time: when it opened and when her last turn ended.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    pub opened: DateTime<Utc>,
    pub last_ended: DateTime<Utc>,
}

/// Whether the wake ends now, and why. `last` is how her last turn ended, `spent_usd` this wake's spend over all its turns and `day_spent_usd` the
/// UTC day's, both read from her trace before the next turn is judged: a turn that completed and crossed the day's cap ends the wake before another
/// turn is taken on lines it would never answer.
pub(crate) fn wake_end(span: &Span, last: &Ended, spent_usd: f64, day_spent_usd: f64, now: DateTime<Utc>, bounds: &AgentTuning) -> Option<End> {
    let seconds = |secs: u64| Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX));
    if matches!(last, Ended::Failed(_)) {
        Some(End::Failed)
    } else if day_spent_usd >= bounds.day_usd || matches!(last, Ended::Cap(Cap::DaySpend)) {
        Some(End::DayCap)
    } else if spent_usd >= bounds.wake_usd || matches!(last, Ended::Cap(Cap::WakeSpend)) {
        Some(End::Spend)
    } else if now - span.opened >= seconds(bounds.span_s) {
        Some(End::Span)
    } else if now - span.last_ended >= seconds(bounds.idle_s) {
        Some(End::Idle)
    } else {
        None
    }
}

/// How long after a poll first sees `delivery` a Mind takes it, in milliseconds. This is the first experiment's stagger, ported from
/// `crates/mind-body/src/persona.rs` at `0fd1232^` (`stagger_ms`, ruling `eureka-body:ruling:unaddressed-tell-stagger-ruled`): none in a direct
/// message, otherwise her rank times `STAGGER_STEP_S`. The Minds the message names (tagged, named, or named by a project, by `address::addresses`
/// over the swarm's addressing) rank first, by a hash of the Mind and the event, and the rest follow them, ranked the same way: the first addressed Mind
/// takes it at once, the others one step apart, so addressing several does not make a chorus, and the later ones read the earlier ones' answers before
/// they give theirs. A rank is the number of Minds in her set whose hash sorts before hers, from the message and the addressing table alone (the
/// sender, who will not take its own message, is not counted), so every process computes the same order with no word between them and nobody is
/// always last. The set is the addressed Minds when she is among them, else the others, after the addressed ones. Verbatim from the first
/// experiment, `own` standing for `config.own_sender`.
pub(crate) fn stagger_ms(own: &Addressee, addressing: &[Addressee], delivery: &ChatDelivery) -> u64 {
    if delivery.is_direct {
        return 0;
    }
    let mut minds: Vec<&Addressee> = addressing.iter().filter(|mind| mind.matrix_id() != delivery.sender).collect();
    minds.sort_unstable_by_key(|mind| mind.matrix_id());
    minds.dedup_by_key(|mind| mind.matrix_id());
    let (addressed, others): (Vec<&Addressee>, Vec<&Addressee>) = minds.into_iter().partition(|mind| if mind.matrix_id() == own.matrix_id() { is_for(mind, delivery) } else { addresses(mind, delivery) });
    let own_is_addressed = addressed.iter().any(|mind| mind.matrix_id() == own.matrix_id());
    let (set, before) = if own_is_addressed { (&addressed, 0) } else { (&others, addressed.len()) };
    let mine = (stagger_hash(own.matrix_id(), &delivery.event_id), own.matrix_id());
    let rank = before + set.iter().filter(|mind| (stagger_hash(mind.matrix_id(), &delivery.event_id), mind.matrix_id()) < mine).count();
    rank as u64 * STAGGER_STEP_S * 1000
}

/// FNV-1a over the Mind, a separator and the event, then murmur3's finalizer so a Mind's order against another changes from event to event
/// (FNV alone leaves it nearly fixed by the Minds' names): fixed by this definition, so every Mind's process computes the same order.
/// Verbatim from the first experiment's `stagger_hash`.
pub(crate) fn stagger_hash(mind: &str, event_id: &str) -> u64 {
    let mut hash = mind.bytes().chain(std::iter::once(0xff)).chain(event_id.bytes()).fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^ (hash >> 33)
}

/// Who she is to the room, as the heartbeat reads it: the one derivation of "this line wakes her", for the open and for every poll of the span.
pub(crate) struct Hearing<'a> {
    pub config: &'a Config,
    pub her: &'a Addressee,
    pub addressing: &'a [Addressee],
    pub own_rooms: &'a [String],
    /// The lines the heartbeat woke her for, read once at the open: the open floor is hers only on those. The heartbeat claims no floor line for a
    /// Mind whose unit is active, so nothing new can appear in it mid-wake.
    pub claimed: &'a [String],
}

impl Hearing<'_> {
    /// For each of `deliveries` (oldest first), whether it wakes her: the heartbeat's `wakes`, or a claim the heartbeat made for her.
    pub(crate) fn waking(&self, deliveries: &[&ChatDelivery]) -> Vec<bool> {
        let mut facts = pending_facts(deliveries, &self.config.own_sender, &self.config.minds, self.own_rooms);
        for (delivery, facts) in deliveries.iter().zip(&mut facts) {
            facts.open_floor &= self.claimed.contains(&delivery.event_id);
        }
        deliveries.iter().zip(&facts).map(|(delivery, facts)| self.claimed.contains(&delivery.event_id) || wakes(self.her, delivery, speaker(self.config, delivery), *facts).is_some()).collect()
    }
}

/// What a poll finds in the mouth that this wake has not dealt with.
pub(crate) struct Found<'a> {
    /// Every line her trace does not hold decided and no turn of this wake has taken, and that has not struck out, oldest first.
    pub fresh: Vec<&'a ChatDelivery>,
    /// Those of `fresh` that wake her.
    pub waking: Vec<&'a ChatDelivery>,
}

/// The lines of `pool` (oldest first) that are new to the wake: not decided by her trace (`done`), not in a turn this wake ran (`taken`), and
/// not a line two wakes failed on, which the next open sets aside.
pub(crate) fn find<'a>(hearing: &Hearing<'_>, pool: &'a [ChatDelivery], done: &BTreeSet<&str>, records: &[Value], taken: &BTreeSet<String>) -> Found<'a> {
    let all: Vec<&ChatDelivery> = pool.iter().collect();
    let flags = hearing.waking(&all);
    let mut found = Found { fresh: vec![], waking: vec![] };
    for (delivery, waking) in all.into_iter().zip(flags) {
        if done.contains(delivery.event_id.as_str()) || taken.contains(&delivery.event_id) || strikes(records, &delivery.event_id) >= STRIKES {
            continue;
        }
        found.fresh.push(delivery);
        if waking {
            found.waking.push(delivery);
        }
    }
    found
}

/// The next turn: the lines it holds, the rooms the wake now has, and the line its failure would strike.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Taking {
    pub hold: Vec<String>,
    pub rooms: Vec<String>,
    /// The oldest waking line, when the turn's waking lines are all in one room: a failure that is no outage strikes it and no other. A turn
    /// over several rooms cannot say which one failed it, and strikes nothing.
    pub strike: Option<String>,
}

/// Whether the wake takes a turn now, and on what. A waking line is taken once it is due (`stagger_ms` from the poll that first saw it); the
/// turn then holds every waking line, due or not (she is never shown a line and kept from the ones before it), and every other new line of the
/// wake's rooms, her own and what is no message included, as the open's `held` does. The room of a waking line joins the wake. A wake that began
/// retreating (the start after one that failed for a reason that is no outage takes one room at a time, so a failure is found in one room alone
/// and strikes that room's oldest line and no innocent room's) takes one room a turn.
pub(crate) fn take(hearing: &Hearing<'_>, found: &Found<'_>, rooms: &[String], retreating: bool, first_seen: &mut BTreeMap<String, DateTime<Utc>>, now: DateTime<Utc>) -> Option<Taking> {
    let oldest_room = found.waking.first().map(|delivery| delivery.room_alias.as_str());
    let waking: Vec<&ChatDelivery> = found.waking.iter().copied().filter(|delivery| !retreating || Some(delivery.room_alias.as_str()) == oldest_room).collect();
    for delivery in &waking {
        first_seen.entry(delivery.event_id.clone()).or_insert(now);
    }
    let due = waking.iter().any(|delivery| now - first_seen[&delivery.event_id] >= Duration::milliseconds(i64::try_from(stagger_ms(hearing.her, hearing.addressing, delivery)).unwrap_or(i64::MAX)));
    if !due {
        return None;
    }
    let mut rooms = rooms.to_vec();
    for delivery in &waking {
        if !rooms.contains(&delivery.room_alias) {
            rooms.push(delivery.room_alias.clone());
        }
    }
    let hold = found.fresh.iter().filter(|delivery| rooms.contains(&delivery.room_alias)).map(|delivery| delivery.event_id.clone()).collect();
    let waking_rooms: BTreeSet<&str> = waking.iter().map(|delivery| delivery.room_alias.as_str()).collect();
    let strike = (waking_rooms.len() == 1).then(|| waking.first().map(|delivery| delivery.event_id.clone())).flatten();
    Some(Taking { hold, rooms, strike })
}

#[cfg(test)]
mod tests;
