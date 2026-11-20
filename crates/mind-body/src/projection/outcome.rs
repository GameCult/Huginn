//! What came of her last turn (map 16.16, as amended by 16.19): what she meant to do, and what happened, which she finds
//! out only now. She acts only by intent in her prose; the Interpreter and the actuator turn it into effects she never
//! sees, so her next packet opens with them, first and under its own guard (`select`).
//!
//! `outcome_of` derives it from one turn's record, and nothing else writes it: no persona-state field, no file. The
//! record is the Interpreter's decision unchanged under `interpreter`, with the actuator's receipts beside it under
//! `posted` (each line that went out: `{event, room, text}`), or `failed` when the turn broke off. The simulator builds
//! it from a turn's report and the lines its room appended; live, it is the C3c commit's trace record, which must carry
//! that shape.
//!
//! What she is told is this module's table, keyed by typed reasons (`Refusal`, `GapKind`), in the packet's one person
//! (her `Forms`). Model text is never what she is told: a gap's `detail` is not read. Her words are shown only as what
//! they are: a draft (she wrote it) or a located passage of her thought. What she cannot be told truly is omitted and
//! reported: an unlocated gap, a kind the contract does not name, a line the record holds no receipt for.

use serde_json::Value;

use super::interpret::{GapKind, Refusal};
use super::select::{Forms, clip, spoken};

/// A line of hers that went out, as the actuator's receipt names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Posted {
    /// The actuator's handle on the line: the mouth's event id live, the line's index in the simulated room.
    pub event: String,
    pub room: String,
    pub text: String,
}

/// Her words as she is shown them: a draft she wrote, or a passage of her thought.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Quote {
    Wrote(String),
    Thought(String),
}

/// Why the actuator did not change a line she meant to add to (B1's refusals; the simulated room's too).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum EditRefusal {
    NotFound,
    NotHers,
    TooLong,
}

/// One thing that came of her last turn, by its typed reason.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Said { room: String, text: String },
    Refused(Refusal, String),
    Gap { kind: GapKind, room: Option<String>, quote: Quote },
    Unfinished(String),
    /// Her words were added after a line of hers.
    Amended { room: String, added: String },
    /// An addition that changed nothing: refused by code (None) or by the actuator.
    NotAmended(Option<EditRefusal>, String),
    /// A note to Self, recorded in her turn's record: never claimed read.
    NoteLeft(String),
    /// A note not left: private, or a second one.
    NoteRefused(Refusal, String),
    Failed,
}

/// What came of her last turn: what she is told, what she is not and why, and the lines that went out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    parts: Vec<Part>,
    /// What the record held that she is not told, and why: reported, never shown to her.
    pub omitted: Vec<String>,
    pub posted: Vec<Posted>,
}

fn words(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// What came of the turn `record` records; None when there is no record. A record with nothing to tell (a chosen silence,
/// nothing drafted, nothing reached for) is an empty outcome, and no section is rendered from it.
pub(crate) fn outcome_of(record: &Value) -> Option<Outcome> {
    if !record.is_object() {
        return None;
    }
    let mut outcome = Outcome::default();
    let decision = &record["interpreter"];
    if record.get("failed").is_some() || decision.get("failed").is_some() {
        outcome.parts.push(Part::Failed);
        return Some(outcome);
    }
    let room = words(&decision["room"]);
    for receipt in record["posted"].as_array().into_iter().flatten() {
        let (Some(event), Some(room), Some(text)) = (words(&receipt["event"]), words(&receipt["room"]), words(&receipt["text"])) else {
            outcome.omitted.push(format!("a receipt without its event, room or text: {receipt}"));
            continue;
        };
        outcome.parts.push(Part::Said { room: room.clone(), text: text.clone() });
        outcome.posted.push(Posted { event, room, text });
    }
    for line in decision["said"].as_array().into_iter().flatten() {
        let went = outcome.posted.iter().any(|posted| Some(posted.room.as_str()) == line["room"].as_str() && Some(posted.text.as_str()) == line["text"].as_str());
        if !went {
            outcome.omitted.push(format!("a line said with no receipt that it went out: {}", line["text"]));
        }
    }
    for refusal in decision["refused"].as_array().into_iter().flatten() {
        match (serde_json::from_value::<Refusal>(refusal["reason"].clone()), words(&refusal["text"])) {
            (Ok(reason @ (Refusal::Echo | Refusal::OverLines)), Some(text)) => outcome.parts.push(Part::Refused(reason, text)),
            (Ok(Refusal::NotAmendable), Some(text)) => outcome.parts.push(Part::NotAmended(None, text)),
            (Ok(reason @ (Refusal::Private | Refusal::SecondNote)), Some(text)) => outcome.parts.push(Part::NoteRefused(reason, text)),
            _ => outcome.omitted.push(format!("a refusal that is no act of hers: {}", refusal["why"])),
        }
    }
    // An amendment is told by the actuator's receipt (`edited`: `{event, refusal}`), never by the decision alone.
    for amended in decision["amended"].as_array().into_iter().flatten() {
        let (Some(room), Some(added)) = (words(&amended["room"]), words(&amended["added"])) else {
            outcome.omitted.push(format!("an amendment without its room or words: {amended}"));
            continue;
        };
        let receipt = record["edited"].as_array().into_iter().flatten().find(|receipt| receipt["event"] == amended["event"]);
        match receipt.map(|receipt| (receipt["refusal"].is_null(), serde_json::from_value::<EditRefusal>(receipt["refusal"].clone()))) {
            Some((true, _)) => outcome.parts.push(Part::Amended { room, added }),
            Some((false, Ok(refusal))) => outcome.parts.push(Part::NotAmended(Some(refusal), added)),
            Some((false, Err(_))) => outcome.omitted.push(format!("an amendment refused for a reason no table names: {}", receipt.map_or(Value::Null, |receipt| receipt["refusal"].clone()))),
            None => outcome.omitted.push(format!("an amendment with no receipt that it was made: {}", amended["added"])),
        }
    }
    for gap in decision["gaps"].as_array().into_iter().flatten() {
        let kind = serde_json::from_value::<GapKind>(gap["kind"].clone()).unwrap_or(GapKind::Unresolved);
        let quote = match (gap["from"].as_str(), words(&gap["words"])) {
            (Some("draft"), Some(text)) => Some(Quote::Wrote(text)),
            (Some("thought"), Some(text)) => Some(Quote::Thought(text)),
            _ => None,
        };
        match quote {
            Some(quote) if kind != GapKind::Unresolved => outcome.parts.push(Part::Gap { kind, room: room.clone(), quote }),
            _ => outcome.omitted.push(format!("a gap she cannot be shown truly (kind {}, from {}): {}", gap["kind"], gap["from"], gap["quote"])),
        }
    }
    // A note is recorded by the record that holds it: the turn's record is Self's inbox.
    for note in decision["suggestions"].as_array().into_iter().flatten() {
        match words(&note["text"]) {
            Some(text) => outcome.parts.push(Part::NoteLeft(text)),
            None => outcome.omitted.push(format!("a note without its words: {note}")),
        }
    }
    if let Some(text) = words(&decision["unfinished"]) {
        outcome.parts.push(Part::Unfinished(text));
    }
    Some(outcome)
}

impl Part {
    /// The line she is told: the table's sentence, in her pronouns, then her words, held to `quote_max` bytes.
    fn line(&self, her: Forms, quote_max: usize) -> String {
        let Forms { subj, cap_subj, poss, .. } = her;
        let quoted = |text: &str| spoken(&clip(text, quote_max));
        let shown = |quote: &Quote| match quote {
            Quote::Wrote(text) => format!("{cap_subj} wrote: {}", quoted(text)),
            Quote::Thought(text) => format!("In {poss} thought: {}", quoted(text)),
        };
        match self {
            Self::Said { room, text } => format!("- {cap_subj} said in {room}: {}", quoted(text)),
            Self::Refused(Refusal::Echo, text) => format!("- These were mostly the words {subj} had just heard, so they did not go out as {poss} own. {}", shown(&Quote::Wrote(text.clone()))),
            Self::Refused(_, text) => format!("- {cap_subj} had already said enough that turn; this did not go out. {}", shown(&Quote::Wrote(text.clone()))),
            Self::Gap { kind, room, quote } => {
                let sentence = match kind {
                    GapKind::Conditional => format!("{cap_subj} wrote words for {} and did not say them.", room.as_deref().unwrap_or("the room")),
                    GapKind::Addressee => format!("{cap_subj} meant this for someone, and it was unclear whom; nothing reached them."),
                    GapKind::Elsewhere => format!("{cap_subj} meant this for another room or another time; nothing reached anyone."),
                    GapKind::MissingAffordance => format!("{cap_subj} reached for this; there is no way to do it from a chat turn yet; it is recorded as a request."),
                    GapKind::Unwritten | GapKind::Unresolved => format!("{cap_subj} meant to say something and did not write the words {subj} would type, so nothing went out."),
                };
                format!("- {sentence} {}", shown(quote))
            }
            Self::Unfinished(text) => format!("- The turn ended before {subj} finished writing it; it did not go out. {}", shown(&Quote::Wrote(text.clone()))),
            Self::Amended { room, added } => format!("- {cap_subj} added to what {subj} said in {room}: {}", quoted(added)),
            Self::NotAmended(refusal, added) => {
                let why = match refusal {
                    None => format!("{cap_subj} meant to add to something {subj} said, and it was not changed."),
                    Some(EditRefusal::NotFound) => format!("The line {subj} meant to add to could not be changed: it is gone."),
                    Some(EditRefusal::NotHers) => format!("The line {subj} meant to add to could not be changed: it is not a line of {poss}."),
                    Some(EditRefusal::TooLong) => format!("The line {subj} meant to add to could not be changed: it would be too long."),
                };
                format!("- {why} {}", shown(&Quote::Wrote(added.clone())))
            }
            Self::NoteLeft(text) => format!("- {cap_subj} left a note for Self: {}. It is in Self's inbox, for when Self next reads it.", quoted(text)),
            Self::NoteRefused(Refusal::SecondNote, text) => format!("- {cap_subj} had already left Self a note that turn. {}", shown(&Quote::Wrote(text.clone()))),
            Self::NoteRefused(_, text) => format!("- {cap_subj} meant to leave Self a note, and it was not left: it carried something {subj} may not pass on. {}", shown(&Quote::Wrote(text.clone()))),
            Self::Failed => format!("- Nothing came of {poss} last moment: it broke off before anything happened, not by {poss} choice."),
        }
    }
}

impl Outcome {
    /// How many lines she is told: none for a chosen silence.
    pub(crate) fn len(&self) -> usize {
        self.parts.len()
    }

    /// The `at`th line she is told, its quotes held to `quote_max` bytes.
    pub(crate) fn line(&self, at: usize, her: Forms, quote_max: usize) -> String {
        self.parts[at].line(her, quote_max)
    }

    /// Every line she is told, whole.
    pub(crate) fn lines(&self, her: Forms) -> Vec<String> {
        (0..self.len()).map(|at| self.line(at, her, usize::MAX)).collect()
    }
}

#[cfg(test)]
mod tests;
