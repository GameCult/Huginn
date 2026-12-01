//! Her side of the conversation (map 16.24.1, K26; map 16.38.3): what she has said and read in this conversation, read from her
//! agent's receipts by one function, `exchange_of`, and rendered whole in her view.
//!
//! The receipts own what she did: each `say` the mouth posted (status `ok`) and each `read` that returned text. This module
//! reads them and nothing else; it writes nothing. The conversation is her acts going back from now while each is within
//! `EXCHANGE_MINUTES` of the next: her lines in the turn's room, and what she read. Past a pause that long, a conversation
//! starts fresh, and what she keeps beyond it is what she chose to remember.
//!
//! In her view: her lines, oldest first, with when; then each distinct thing she read once, its latest result whole, after a
//! heading in code's words. Under `exchange_bytes`, with the shrinking window of 16.23.5: whole lines and whole results drop
//! from the old end and the heading says since when. Nothing is counted.

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::domain::floor_minute;
use super::read::ReadRequest;
use super::select::{Forms, capitalized, coarse, spoken};

/// How long a pause ends a conversation (Q-G (a)): her acts belong to one conversation while each is within this many minutes
/// of the next.
pub(crate) const EXCHANGE_MINUTES: i64 = 30;

/// One thing she did in the conversation, in code's words: a line of hers, or a read and its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Did {
    pub(crate) at: DateTime<Utc>,
    pub(crate) text: String,
}

/// Her side of the conversation, oldest first: her lines, then each distinct read once with its latest result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Exchange {
    pub(crate) lines: Vec<Did>,
    pub(crate) reads: Vec<Shown>,
    /// When the conversation began: her first act in it.
    pub(crate) since: Option<DateTime<Utc>>,
}

/// A read's latest result as her view shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    pub(crate) at: DateTime<Utc>,
    pub(crate) key: String,
    pub(crate) text: String,
}

/// An act of hers in `room`, from a receipt row: a line the mouth posted there, or a read that returned text.
fn act<'a>(row: &'a Value, room: &str) -> Option<(DateTime<Utc>, &'a Value)> {
    let receipt = &row["receipt"];
    let at = row["at"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok())?.with_timezone(&Utc);
    let ours = row["agent"] == "receipt" && receipt["status"] == "ok" && match receipt["tool"].as_str() {
        Some("say") => receipt["fields"]["room"] == room,
        Some("read") => true,
        _ => false,
    };
    ours.then_some((at, receipt))
}

/// Her side of the conversation in `room` as `records` (her trace's rows, oldest first) hold it, at `now`.
pub(crate) fn exchange_of(records: &[Value], room: &str, now: DateTime<Utc>, her: Forms) -> Exchange {
    // Her acts, newest first, while each is within the window of the one after it (now, for the newest).
    let mut kept: Vec<(DateTime<Utc>, &Value)> = Vec::new();
    let mut next = now;
    for (at, receipt) in records.iter().rev().filter_map(|row| act(row, room)) {
        if next - at > chrono::Duration::minutes(EXCHANGE_MINUTES) {
            break;
        }
        kept.push((at, receipt));
        next = at;
    }
    kept.reverse();
    let mut exchange = Exchange { since: kept.first().map(|(at, _)| *at), ..Exchange::default() };
    for (at, receipt) in kept {
        let fields = &receipt["fields"];
        if receipt["tool"] == "say" {
            if let Some(text) = fields["text"].as_str() {
                exchange.lines.push(Did { at, text: format!("- {}: {}", coarse(at, now), spoken(text)) });
            }
            continue;
        }
        let (Some(kind), Some(target), Some(text)) = (fields["kind"].as_str(), fields["target"].as_str(), fields["text"].as_str()) else { continue };
        let Ok(request) = ReadRequest::from_target(kind, target) else { continue };
        let what = request.named().unwrap_or_else(|| format!("{} own mind", her.poss));
        // Each distinct thing once, its latest result.
        exchange.reads.retain(|done| done.key != request.normal());
        let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(3) + 1);
        exchange.reads.push(Shown { at, key: request.normal(), text: format!("{} read {what} ({}):
{fence}
{text}
{fence}", capitalized(her.subj), coarse(at, now)) });
    }
    exchange
}

/// Her side of the conversation as her view shows it, under `budget` bytes, heading included, and the reads it shows:
/// everything, or, when it does not fit, the window shrunk from its old end a whole minute at a time, whole lines and
/// whole results only, the heading saying since when. Empty when she has done nothing here, or not even the newest fits.
pub(crate) fn render(exchange: &Exchange, her: Forms, budget: usize, now: DateTime<Utc>) -> String {
    let Some(mut start) = exchange.lines.iter().map(|did| did.at).chain(exchange.reads.iter().map(|shown| shown.at)).min() else { return String::new() };
    let mut shrunk = false;
    loop {
        let lines: Vec<&Did> = exchange.lines.iter().filter(|did| did.at >= start).collect();
        let reads: Vec<&Shown> = exchange.reads.iter().filter(|shown| shown.at >= start).collect();
        if lines.is_empty() && reads.is_empty() {
            return String::new();
        }
        let since = if shrunk { format!(" since {}", coarse(start, now)) } else { String::new() };
        let heading = format!("What {} {} said and read in this conversation{since}:", her.subj, her.has);
        let block = std::iter::once(heading).chain(lines.iter().map(|did| did.text.clone())).chain(reads.iter().map(|shown| shown.text.clone())).collect::<Vec<_>>().join("\n");
        if block.len() <= budget {
            return block;
        }
        let oldest = lines.iter().map(|did| did.at).chain(reads.iter().map(|shown| shown.at)).min().unwrap_or(now);
        start = floor_minute(oldest) + chrono::Duration::minutes(1);
        shrunk = true;
    }
}

#[cfg(test)]
mod tests;
