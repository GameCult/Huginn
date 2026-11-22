//! Her side of the conversation (map 16.24.1, K26): what she has said and read in this conversation, read from her turn
//! records by one function, `exchange_of`, beside `outcome::outcome_of`, and rendered whole in her view.
//!
//! The turn record owns what she did: the lines that went out (its receipts), the additions made, and each read with its
//! request and what it returned. This module reads it and nothing else; it writes nothing. The conversation is her turns
//! in the turn's room going back while each is within `EXCHANGE_MINUTES` of the next, from now: past a pause that long,
//! a conversation starts fresh, and what she keeps beyond it is what she chose to remember. The window is one constant,
//! the recommended answer to the operator's open question Q-G (a); if she rules otherwise, it is this number.
//!
//! In her view: her lines, oldest first, with when and what each replied to, her additions folded into them; then each
//! distinct thing she read once, its latest result whole, after a heading in code's words. Under `exchange_bytes`, with
//! the shrinking window of 16.23.5: whole lines and whole results drop from the old end and the heading says since when.
//! Nothing is counted. A read whose latest result is in her view is not performed again (`interpret::reading`).

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::domain::floor_minute;
use super::read::{ReadRefusal, ReadRequest};
use super::select::{Forms, capitalized, coarse, spoken};

/// How long a pause ends a conversation (Q-G (a)): her turns in a room belong to one conversation while each is within
/// this many minutes of the next.
pub(crate) const EXCHANGE_MINUTES: i64 = 30;

/// One thing she did in the conversation, in code's words: a line of hers, or a read and its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Did {
    pub(crate) at: DateTime<Utc>,
    pub(crate) text: String,
}

/// Her side of the conversation, oldest first: her lines, then each distinct read once with its latest result; and
/// every read she made in it, shown or not, found or not, by its normal form (Soul's R7).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Exchange {
    pub(crate) lines: Vec<Did>,
    pub(crate) reads: Vec<Shown>,
    pub(crate) tried: Vec<Tried>,
    /// When the conversation began: her first turn in it. What she closed since is still listed (Soul's R7).
    pub(crate) since: Option<DateTime<Utc>>,
    /// Every read a rule refused in it, as `kind target (why)`, once each: shown to the Interpreter so it never names the
    /// same refused read again (Soul's R8). A cap's refusal is not here: it is temporary (Soul's R9).
    pub(crate) refused: Vec<String>,
}

/// A refused read as the Interpreter is shown it, `kind target (why)`; none for a cap's refusal (reads a wake, bytes a
/// wake, her prose's length), which lasts only the wake it happened in, so the read may be made next wake (Soul's R9).
pub(crate) fn refused_read(refused: &Value) -> Option<String> {
    let cap = serde_json::from_value::<ReadRefusal>(refused["why"].clone()).is_ok_and(ReadRefusal::cap);
    (!cap).then(|| format!("{} {} ({})", refused["read"]["kind"].as_str().unwrap_or("?"), refused["read"]["target"].as_str().unwrap_or("?").trim(), refused["why"].as_str().unwrap_or("?")))
}

/// A read's latest result as her view shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    pub(crate) at: DateTime<Utc>,
    pub(crate) key: String,
    pub(crate) text: String,
}

/// A read she made in this conversation: its normal form, whether it found anything, what it was in code's words, and when
/// she made it (K64: a promise made after it is kept by what she has).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Tried {
    pub(crate) key: String,
    pub(crate) found: bool,
    pub(crate) what: String,
    pub(crate) at: DateTime<Utc>,
}

fn at_of(record: &Value) -> Option<DateTime<Utc>> {
    record["interpreter"]["at_ms"].as_i64().and_then(DateTime::from_timestamp_millis)
}

/// Her side of the conversation in `room` as `records` (her turn records, oldest first) hold it, at `now`.
pub(crate) fn exchange_of(records: &[Value], room: &str, now: DateTime<Utc>, her: Forms) -> Exchange {
    // Her turns in this room, newest first, while each is within the window of the one after it (now, for the newest).
    let mut kept: Vec<(&Value, DateTime<Utc>)> = Vec::new();
    let mut next = now;
    for record in records.iter().rev() {
        let Some(at) = at_of(record) else { continue };
        if record["interpreter"]["room"].as_str() != Some(room) {
            continue;
        }
        if next - at > chrono::Duration::minutes(EXCHANGE_MINUTES) {
            break;
        }
        kept.push((record, at));
        next = at;
    }
    kept.reverse();
    let mut exchange = Exchange { since: kept.first().map(|(_, at)| *at), ..Exchange::default() };
    for (record, at) in &kept {
        let decision = &record["interpreter"];
        for receipt in record["posted"].as_array().into_iter().flatten() {
            let (Some(text), Some(event)) = (receipt["text"].as_str(), receipt["event"].as_str()) else { continue };
            if receipt["room"].as_str() != Some(room) {
                continue;
            }
            let reply = decision["said"].as_array().into_iter().flatten().find(|line| line["text"].as_str() == Some(text)).and_then(|line| line["in_reply_to"]["who"].as_str()).map_or_else(String::new, |who| format!(", replying to {who}"));
            // Her additions to this line, made in any turn of the conversation, folded into it.
            let added: Vec<String> = kept
                .iter()
                .flat_map(|(later, _)| later["interpreter"]["amended"].as_array().cloned().unwrap_or_default().into_iter().filter(move |amended| later["edited"].as_array().into_iter().flatten().any(|receipt| receipt["event"] == amended["event"] && receipt["refusal"].is_null())))
                .filter(|amended| amended["event"].as_str() == Some(event))
                .filter_map(|amended| amended["added"].as_str().map(|added| format!(" ({} added: {})", her.subj, spoken(added))))
                .collect();
            exchange.lines.push(Did { at: *at, text: format!("- {}{reply}: {}{}", coarse(*at, now), spoken(text), added.join("")) });
        }
        for refused in decision["read_refused"].as_array().into_iter().flatten().filter_map(refused_read) {
            if !exchange.refused.contains(&refused) {
                exchange.refused.push(refused);
            }
        }
        for read in decision["reads"].as_array().into_iter().flatten() {
            let Ok(request) = serde_json::from_value::<ReadRequest>(read["request"].clone()) else { continue };
            let found = read["ok"] == true;
            if found || read["failure"] == "not_found" {
                exchange.tried.retain(|tried| tried.key != request.normal());
                exchange.tried.push(Tried { key: request.normal(), found, what: read["what"].as_str().unwrap_or_default().to_owned(), at: *at });
            }
        }
        for read in decision["reads"].as_array().into_iter().flatten().filter(|read| read["ok"] == true) {
            let (Ok(request), Some(what), Some(text)) = (serde_json::from_value::<ReadRequest>(read["request"].clone()), read["what"].as_str(), read["text"].as_str()) else { continue };
            // Each distinct thing once, its latest result.
            exchange.reads.retain(|done| done.key != request.normal());
            let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(longest.max(3) + 1);
            exchange.reads.push(Shown { at: *at, key: request.normal(), text: format!("{} read {what} ({}):\n{fence}\n{text}\n{fence}", capitalized(her.subj), coarse(*at, now)) });
        }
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
