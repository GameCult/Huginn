//! What came of her acts since her last wake (map 16.38.2, item 7; 16.38.5): what she said and where, what was refused or is
//! unknown, what was read, what the shell did, what she asked for, and what of her state was not kept. She finds it out only
//! now, so her next packet opens with it, first and under its own guard (`select`).
//!
//! `told` is the one derivation of what she is told: every row of her trace from the start of her last completed wake on
//! (its `began`, the place her trace had when that wake's packet was read). Those are the receipts her last wake's agent
//! earned, the settlements of sends a start made since, the Interpreter's receipt, the lines set aside and any wake that
//! failed since (told once, however many). Nothing is stamped as told: the next completed wake moves the window past them.
//! `outcome_of` renders those rows by tool and status, and nothing else writes what she is told. Code wrote every receipt;
//! no model's text is ever a row, and a row this table does not name is omitted and reported, never guessed at.
//!
//! Each row renders in two forms from the one table (map 16.29.10): `told`, her words verbatim, which opens her view (the
//! Persona's); and `event`, the same sentence with every quote clause removed, which opens the Projector's packet. That holds
//! by type (map 16.30.3, K46): every text of a row is `Words`, which only `Form::words` reads, and the event form reads none; a
//! read is named to the Projector by a closed `EventPhrase`, never by its address or search words.

use serde_json::Value;

use self::form::{Form, ReadName, Words};
use super::read::{ReadFailure, ReadRequest};
use super::select::{Forms, capitalized};
use super::turn::{completed, failed, is_wake};

/// Her words in a row, and the forms a row is rendered in (K46). The text a `Words` holds is private to this module, so
/// nothing outside it can format one: a row's sentence asks its `Form` for each slot, and the event form answers none.
mod form {
    use super::super::read::ReadRequest;
    use super::super::select::{Forms, clip, spoken};

    /// Words of a record's text: a line she said, a path she wrote, a tool she asked for. No `Display`, `Deref`,
    /// `AsRef<str>` or accessor; its only reader is `Form::words`.
    #[derive(Clone, PartialEq, Eq)]
    pub(super) struct Words(String);

    impl std::fmt::Debug for Words {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "Words({} bytes)", self.0.len())
        }
    }

    impl Words {
        pub(super) fn new(text: String) -> Self {
            Self(text)
        }
    }

    /// A repo or a campaign, named to the Projector only when it is in her domain (map 16.30.3).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct Name(String);

    impl Name {
        fn named<'a>(&'a self, domain: &[String]) -> Option<&'a str> {
            domain.iter().any(|mine| mine.eq_ignore_ascii_case(&self.0)).then_some(self.0.as_str())
        }
    }

    /// What she read, as the Projector is told it: its kind, and for her own repos and campaigns its name. No search
    /// words, address or host survive into it.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum EventPhrase {
        WebPage,
        RepoListing(Name),
        RepoFile(Name),
        PullRequest(Name, u32),
        Commit(Name),
        RepoSearch(Name),
        Campaign(Name),
        OwnMind,
    }

    impl EventPhrase {
        fn of(request: &ReadRequest) -> Self {
            match request {
                ReadRequest::Mind(_) => Self::OwnMind,
                ReadRequest::Campaign(slug) => Self::Campaign(Name(slug.clone())),
                ReadRequest::Web(_) => Self::WebPage,
                ReadRequest::Repo(target) => {
                    let start = target.find('/').map_or(0, |at| at + 1);
                    let end = target[start..].find(['/', '#', '@', '?']).map_or(target.len(), |at| start + at);
                    let (repo, suffix) = (Name(target[..end].to_owned()), &target[end..]);
                    match suffix.chars().next() {
                        Some('/') => Self::RepoFile(repo),
                        Some('@') => Self::Commit(repo),
                        Some('?') => Self::RepoSearch(repo),
                        Some('#') => suffix[1..].parse().map_or(Self::RepoListing(repo.clone()), |number| Self::PullRequest(repo, number)),
                        _ => Self::RepoListing(repo),
                    }
                }
            }
        }

        fn phrase(&self, her: Forms, domain: &[String]) -> String {
            let repo = |name: &Name| name.named(domain).unwrap_or("a GameCult repo").to_owned();
            match self {
                Self::WebPage => "a web page".to_owned(),
                Self::RepoListing(name) => format!("{} on the forge", repo(name)),
                Self::RepoFile(name) => format!("a file in {}", repo(name)),
                Self::PullRequest(name, number) => match name.named(domain) {
                    Some(name) => format!("pull request #{number} in {name}"),
                    None => "a pull request in a GameCult repo".to_owned(),
                },
                Self::Commit(name) => format!("a commit in {}", repo(name)),
                Self::RepoSearch(name) => format!("a search of {}", repo(name)),
                Self::Campaign(name) => format!("what was ruled lately in {}", name.named(domain).unwrap_or("a campaign")),
                Self::OwnMind => format!("{} own mind", her.poss),
            }
        }
    }

    /// A read as a row names it, built once from its request: `told`, code's words for it in her view (none for her own
    /// mind, whose words are her pronoun's), and `event`, the Projector's.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct ReadName {
        told: Option<Words>,
        event: EventPhrase,
    }

    impl ReadName {
        pub(super) fn of(request: &ReadRequest) -> Self {
            Self { told: request.named().map(Words), event: EventPhrase::of(request) }
        }
    }

    /// The form a row is rendered in: `Told`, her view, her words verbatim and held to a byte count; `Event`, the
    /// Projector's, no words at all and each read by its phrase, under her domain.
    #[derive(Clone, Copy, Debug)]
    pub(super) enum Form<'a> {
        Told(usize),
        Event(&'a [String]),
    }

    impl Form<'_> {
        /// A slot's words in this form, or None and the row's sentence without them.
        pub(super) fn words(&self, words: &Words) -> Option<String> {
            match self {
                Self::Told(quote_max) => Some(spoken(&clip(&words.0, *quote_max))),
                Self::Event(_) => None,
            }
        }

        /// A person's name in this form: the told and reported forms name them, the event form names no one.
        pub(super) fn name(&self, who: &str) -> Option<String> {
            match self {
                Self::Told(_) => Some(who.to_owned()),
                Self::Event(_) => None,
            }
        }

        /// What a read was, in this form.
        pub(super) fn read(&self, name: &ReadName, her: Forms) -> String {
            match (self, &name.told) {
                (Self::Event(domain), _) => name.event.phrase(her, domain),
                (_, Some(told)) => told.0.clone(),
                (_, None) => name.event.phrase(her, &[]),
            }
        }
    }
}

/// What a row of her trace tells her, typed by tool and status.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    /// A say the mouth posted.
    Said { room: String, text: Words },
    /// A say refused, and why in code's words.
    SayRefused { room: String, text: Words, why: &'static str },
    /// A say nothing was sent of.
    NotSent { room: String, text: Words },
    /// A say that may or may not have gone out.
    Unknown { room: String, text: Words },
    Read { what: ReadName },
    ReadFailed { what: ReadName, failure: ReadFailure },
    /// A command in her box: whether it exited cleanly, why not, and the files it wrote.
    Shell { ok: bool, why: Option<Words>, wrote: Vec<Words> },
    /// A tool she asked Self for.
    Requested { what: Words },
    /// A tool call refused for a reason that is no say's (arguments that did not fit, no such tool).
    Refused { tool: Words },
    /// Her agent's turn stopped at a bound.
    Cap,
    /// A wake that failed, once however many.
    Failed,
    /// What she meant to keep of a wake was not kept.
    NotKept,
    /// A waking line whose wakes failed twice, acked past with no third try.
    SetAside { room: Option<String>, line: Option<(String, Words)> },
}

/// What came of her acts: what she is told, and what her rows held that she is not told, and why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    parts: Vec<Part>,
    /// What the rows held that she is not told, and why: reported, never shown to her.
    pub omitted: Vec<String>,
}

fn words(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn words_of(value: &Value) -> Option<Words> {
    words(value).map(Words::new)
}

/// The rows of her trace she is told at her next wake: every row from the start of her last completed wake on that tells
/// something (an agent's receipt, the Interpreter's receipt, a line set aside, a wake that failed). A wake record from before
/// wakes recorded where they began opens the window one past its own place.
pub(crate) fn told(records: &[Value]) -> Vec<Value> {
    let from = records.iter().filter(|record| completed(record)).filter_map(|record| record["began"].as_u64().or_else(|| record["seq"].as_u64().map(|seq| seq + 1))).max().unwrap_or(0);
    let tells = |record: &Value| record["agent"] == "receipt" || record["kind"] == "interpreter" || record.get("set_aside").is_some() || (is_wake(record) && failed(record));
    records.iter().filter(|record| record["seq"].as_u64().is_some_and(|seq| seq >= from) && tells(record)).cloned().collect()
}

/// What `rows` (from `told`) tell her; None when there are none.
pub(crate) fn outcome_of(rows: &[Value]) -> Option<Outcome> {
    if rows.is_empty() {
        return None;
    }
    let mut outcome = Outcome::default();
    let mut wake_failed = false;
    for row in rows {
        if is_wake(row) && failed(row) {
            wake_failed = true;
        } else if row.get("set_aside").is_some() {
            for line in row["set_aside"].as_array().into_iter().flatten() {
                outcome.parts.push(Part::SetAside { room: words(&line["room"]), line: words(&line["sender"]).zip(words_of(&line["text"])) });
            }
        } else if row["kind"] == "interpreter" {
            if row["status"] != "ok" {
                outcome.parts.push(Part::NotKept);
            }
        } else {
            match receipt_part(&row["receipt"]) {
                Ok(part) => outcome.parts.push(part),
                Err(why) => outcome.omitted.push(format!("{why}: {}", row["receipt"])),
            }
        }
    }
    if wake_failed {
        outcome.parts.push(Part::Failed);
    }
    outcome.parts.sort_by_key(Part::rank);
    Some(outcome)
}

/// One receipt's row, by its tool and status, or why it names none.
fn receipt_part(receipt: &Value) -> Result<Part, &'static str> {
    let fields = &receipt["fields"];
    let room = || words(&fields["room"]).ok_or("a say receipt with no room");
    let text = || words_of(&fields["text"]).ok_or("a say receipt with no words");
    let read = || serde_json::from_value::<ReadRequest>(serde_json::json!({ "kind": fields["kind"], "target": fields["target"] })).map(|request| ReadName::of(&request)).map_err(|_| "a read receipt that names no read");
    Ok(match (receipt["tool"].as_str(), receipt["status"].as_str()) {
        (Some("say"), Some("ok")) => Part::Said { room: room()?, text: text()? },
        (Some("say"), Some("refused")) => Part::SayRefused { room: room()?, text: text()?, why: refusal_words(fields["refusal"].as_str().unwrap_or_default()) },
        (Some("say"), Some("not_sent")) => Part::NotSent { room: room()?, text: text()? },
        (Some("say"), Some("unknown")) => Part::Unknown { room: room()?, text: text()? },
        (Some("read"), Some("ok")) => Part::Read { what: read()? },
        (Some("read"), Some("error")) => Part::ReadFailed { what: read()?, failure: serde_json::from_value(fields["failure"].clone()).map_err(|_| "a failed read with no failure")? },
        (Some("shell"), Some(status @ ("ok" | "error"))) => Part::Shell { ok: status == "ok", why: words_of(&fields["why"]), wrote: fields["wrote"].as_array().into_iter().flatten().filter_map(words_of).collect() },
        (Some("request_tool"), Some("ok")) => Part::Requested { what: words_of(&fields["what"]).ok_or("a tool request with no tool")? },
        (Some("agent"), Some("cap")) => Part::Cap,
        (Some(tool), Some("refused")) => Part::Refused { tool: Words::new(tool.to_owned()) },
        _ => return Err("a receipt no row of hers names"),
    })
}

/// A say's refusal in code's words, from the mouth's name or the executor's own.
fn refusal_words(refusal: &str) -> &'static str {
    match refusal {
        "room_unsettled" => "an earlier line there had no known outcome yet",
        "RoomMoved" => "the room had moved on past what was seen",
        "Brake" => "a brake was held",
        "UnknownRoom" => "the room is not one the mouth speaks in",
        "EmptyText" => "it had no words",
        _ => "the mouth would not take it",
    }
}

impl Part {
    /// Where the part falls in what she is told: what broke, then what did not happen, then what happened.
    fn rank(&self) -> u8 {
        match self {
            Self::Failed => 0,
            Self::SetAside { .. } | Self::NotKept | Self::SayRefused { .. } | Self::NotSent { .. } | Self::Unknown { .. } | Self::ReadFailed { .. } | Self::Refused { .. } | Self::Cap | Self::Shell { ok: false, .. } => 1,
            Self::Said { .. } | Self::Read { .. } | Self::Shell { ok: true, .. } | Self::Requested { .. } => 2,
        }
    }

    /// The row in one form: code's sentence, every slot of words the form's (K46), so the event form carries none.
    fn line(&self, her: Forms, form: Form) -> String {
        let Forms { subj, cap_subj, obj, poss, has, .. } = her;
        let said = |text: &Words| form.words(text).map_or_else(|| "said a line".to_owned(), |quote| format!("said {quote}"));
        let line = match self {
            Self::Said { room, text } => match form.words(text) {
                Some(quote) => format!("{} has, from {obj}: {quote}.", capitalized(room)),
                None => format!("{} has a line from {obj}.", capitalized(room)),
            },
            Self::SayRefused { room, text, why } => format!("{cap_subj} {} in {room}, and it did not go out: {why}.", said(text)),
            Self::NotSent { room, text } => format!("{cap_subj} {} in {room}, and nothing of it was sent.", said(text)),
            Self::Unknown { room, text } => format!("{cap_subj} {} in {room}, and it may or may not have gone out.", said(text)),
            Self::Read { what } => format!("{cap_subj} read {}.", form.read(what, her)),
            Self::ReadFailed { what, failure } => format!("{cap_subj} reached for {} and could not read it: {}.", form.read(what, her), failure.words()),
            Self::Shell { ok, why, wrote } => {
                let ran = match (ok, why.as_ref().and_then(|why| form.words(why))) {
                    (true, _) => format!("{cap_subj} ran a command in {poss} box, and it finished."),
                    (false, Some(why)) => format!("{cap_subj} ran a command in {poss} box, and it did not finish cleanly: {why}."),
                    (false, None) => format!("{cap_subj} ran a command in {poss} box, and it did not finish cleanly."),
                };
                let files: Vec<String> = wrote.iter().filter_map(|path| form.words(path)).collect();
                match (wrote.len(), files.is_empty()) {
                    (0, _) => ran,
                    (1, true) => format!("{ran} It wrote a file."),
                    (count, true) => format!("{ran} It wrote {count} files."),
                    (_, false) => format!("{ran} It wrote {}.", files.join(", ")),
                }
            }
            Self::Requested { what } => match form.words(what) {
                Some(quote) => format!("{cap_subj} asked Self for a tool: {quote}. Self reads it later; nothing happens by itself."),
                None => format!("{cap_subj} asked Self for a tool. Self reads it later; nothing happens by itself."),
            },
            Self::Refused { tool } => match form.words(tool) {
                Some(tool) => format!("{cap_subj} reached for {tool}, and it was refused."),
                None => format!("{cap_subj} reached for a tool, and it was refused."),
            },
            Self::Cap => format!("{cap_subj} {has} done as much as one wake allows, and stopped there."),
            Self::Failed => format!("Nothing {subj} meant last time happened: the wake broke off, not by {poss} choice."),
            Self::NotKept => format!("What {subj} meant to keep from that wake was not kept."),
            Self::SetAside { room, line } => {
                let place = room.clone().unwrap_or_else(|| "the room".to_owned());
                match line.as_ref().and_then(|(sender, text)| form.name(sender).zip(form.words(text))) {
                    Some((sender, quote)) => format!("Nothing reached {place}. {} wake on {sender}'s line {quote} failed twice, so it was set aside.", capitalized(poss)),
                    None => format!("Nothing reached {place}. {} wake on a line there failed twice, so it was set aside.", capitalized(poss)),
                }
            }
        };
        format!("- {line}")
    }
}

impl Outcome {
    /// How many lines she is told.
    pub(crate) fn len(&self) -> usize {
        self.parts.len()
    }

    /// The `at`th line in the Persona's form, its quotes held to `quote_max` bytes.
    pub(crate) fn told(&self, at: usize, her: Forms, quote_max: usize) -> String {
        self.parts[at].line(her, Form::Told(quote_max))
    }

    /// The `at`th line in the Projector's form: no words, and a read named only by its kind and, when it is in her
    /// `domain` (repo and campaign names), its name.
    pub(crate) fn event(&self, at: usize, her: Forms, domain: &[String]) -> String {
        self.parts[at].line(her, Form::Event(domain))
    }

    /// Every line she is told, whole: the report's.
    pub(crate) fn lines(&self, her: Forms) -> Vec<String> {
        (0..self.len()).map(|at| self.told(at, her, usize::MAX)).collect()
    }
}

#[cfg(test)]
mod tests;
