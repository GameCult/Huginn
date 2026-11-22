//! What came of her last turn (map 16.16, as amended by 16.19 and 16.20): what she meant to do, and what happened, which
//! she finds out only now. She acts only by intent in her prose; the Interpreter and the actuator turn it into effects she
//! never sees, so her next packet opens with them, first and under its own guard (`select`).
//!
//! `outcome_of` derives it from one turn's record, and nothing else writes it: no persona-state field, no file. The
//! record is one of two shapes, never both (map 16.20.7): the Interpreter's decision unchanged under `interpreter`, with
//! the actuator's receipts beside it (`posted`, each line that went out as `{event, room, text}`; `edited`) and
//! `broke_after` when a later step broke; or `failed` alone, when the turn sent nothing and broke off. The simulator
//! builds it from a turn's report and the lines its room appended; live, it is the C3c commit's trace record, which must
//! carry that shape.
//!
//! Every line she is told says two things, in this order (map 16.20.5): what reached the room, which `Part::reached`
//! derives from the receipts alone (I16.10), and then what will not happen by itself, from the typed reason (`Refusal`,
//! `GapKind`), in the packet's one person (her `Forms`). No other clause says what reached the room. Model text is
//! never what she is told: a gap's `detail` is not read. Her words are shown only as what they are: a draft (she wrote
//! it) or a located passage of her thought. What she cannot be told truly is omitted and reported: an unlocated gap, a
//! kind the contract does not name, a line the record holds no receipt for, a malformed record.
//!
//! Each row renders in two forms from the one table (map 16.29.10): `told`, her words verbatim, which opens her view (the
//! Persona's, never bound by I16.7); and `event`, the same sentence with every quote clause removed, which opens the
//! Projector's packet. The Projector sees what came of her intent, never her words or anyone's.
//!
//! That holds by type (map 16.30.3, K46): every text of a record a row carries is `Words`, which only `Form::words` reads,
//! and the event form reads none; a read is named to the Projector by a closed `EventPhrase`, never by its address or
//! search words. A person a row names is a `Person` (K53): the record's name in her view, and to the Projector only a
//! `Who`, built here from the id the record carries beside the name.

use serde_json::Value;

use self::form::{Form, Person, ReadName, Words};
use super::commit::{How, Needs, Refusal as StateRefusal};
use super::interpret::{GapKind, MAX_LINES, Refusal};
use super::read::{ReadFailure, ReadRefusal, ReadRequest};
use super::select::{Forms, Names, capitalized, who_of};

/// Her words in a row, and the forms a row is rendered in (K46). The text a `Words` holds is private to this module, so
/// nothing outside it can format one: a row's sentence asks its `Form` for each slot, and the event form answers none.
mod form {
    use super::super::read::ReadRequest;
    use super::super::select::{Forms, Who, clip, spoken};

    /// Words of a record's text: a draft, a line, a passage of her thought, a promise's words. No `Display`, `Deref`,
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

        /// Whether these words are exactly `text`: `settle`'s check against a receipt, which reads none of them out.
        pub(super) fn is(&self, text: &str) -> bool {
            self.0 == text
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

        /// Whether it is a search: it finds things and reads none of them.
        pub(super) fn search(&self) -> bool {
            matches!(self.event, EventPhrase::RepoSearch(_))
        }
    }

    /// A person a row names (K53): `told`, the record's name for them, which her view shows; `event`, who they are to
    /// her as the Projector is told it (`Who`). Only `Form::person` reads either, so the event form cannot name anyone by
    /// a display name or a Matrix id.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct Person {
        told: String,
        event: Who,
    }

    impl Person {
        pub(super) fn new(told: String, event: Who) -> Self {
            Self { told, event }
        }
    }

    /// The form a row is rendered in: `Told`, her view, her words verbatim and held to a byte count; `Event`, the
    /// Projector's, no words at all and each read by its phrase, under her domain; `Report`, what is reported and never
    /// shown to anyone, her words raw.
    #[derive(Clone, Copy, Debug)]
    pub(super) enum Form<'a> {
        Told(usize),
        Event(&'a [String]),
        Report,
    }

    impl Form<'_> {
        /// A slot's words in this form, or None and the row's sentence without them.
        pub(super) fn words(&self, words: &Words) -> Option<String> {
            match self {
                Self::Told(quote_max) => Some(spoken(&clip(&words.0, *quote_max))),
                Self::Report => Some(words.0.clone()),
                Self::Event(_) => None,
            }
        }

        /// Who a person is, in this form: the record's name, or the Projector's `Who`.
        pub(super) fn person(&self, person: &Person) -> String {
            match self {
                Self::Event(_) => person.event.to_string(),
                Self::Told(_) | Self::Report => person.told.clone(),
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

/// A line of hers that went out, as the actuator's receipt names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Posted {
    /// The actuator's handle on the line: the mouth's event id live, the line's index in the simulated room.
    pub event: String,
    pub room: String,
    pub text: String,
    /// When it went out, in ms: the receipt's own time, else the decision's (`at_ms`); none when the record has neither.
    /// What a hold measures her listed lines against (K51).
    pub at_ms: Option<u64>,
}

/// Her words as she is shown them: a draft she wrote, or a passage of her thought; or, for a draft refused as an echo,
/// none of its words (`Sent`), as the echo's own line shows none.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Quote {
    Wrote(Words),
    Thought(Words),
    Sent,
}

/// A promise's status as her record shows it, when a close was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Open,
    Blocked,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Open => "open",
            Self::Blocked => "blocked",
        })
    }
}

/// Why the actuator did not change a line she meant to add to (B1's refusals; the simulated room's too).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum EditRefusal {
    NotFound,
    NotHers,
    TooLong,
}

/// One thing that came of her last turn, by its typed reason. A part that reached the room carries the receipt that says
/// so (`Said`, `Promise`, `Amended`; a note's receipt is the record that holds it); every other part names the room that
/// nothing reached, when the record names one.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    /// A posted receipt.
    Said { room: String, text: Words },
    /// A posted receipt whose line promises an act she has no way to do: a `missing_affordance` gap naming it (16.20.6).
    Promise { room: String, text: Words },
    /// `reach`, on this row and the other rows of a draft that did not go out: a `missing_affordance` gap names the draft,
    /// told as a clause of this row (K63), never as a row of its own.
    Refused { reason: Refusal, room: Option<String>, text: Words, reach: bool },
    Gap { kind: GapKind, room: Option<String>, quote: Quote, reach: bool },
    /// A draft she did not finish: the turn ended first, or the length limit cut it (`by_limit`, Soul's R6).
    Unfinished { room: Option<String>, text: Words, by_limit: bool },
    /// An edited receipt with no refusal: her words were added after a line of hers; `promise` when a
    /// `missing_affordance` gap names the addition's draft (map 16.21).
    Amended { room: String, added: Words, promise: bool },
    /// An addition that changed nothing: refused by code (None) or by the actuator.
    NotAmended { refusal: Option<EditRefusal>, room: Option<String>, added: Words, reach: bool },
    /// A note to Self, recorded in her turn's record: never claimed read.
    NoteLeft(Words),
    /// A note not left: private, or a second one.
    NoteRefused(Refusal),
    Failed,
    /// Receipts went out, and a later step of the turn broke (C3c's `broke_after`, 16.20.7).
    BrokeAfter { room: Option<String> },
    /// A promise of hers the commit closed (map 16.22.1, 16.22.7): told once, here, and never again. `to` is whom she
    /// promised, none for the room; `by` is who let her off it, for a release.
    Closed { how: How, to: Option<Person>, words: Words, room: String, by: Option<Person> },
    /// A promise the commit opened from an act her line said she was doing now, which nothing in her turn did (K61, map
    /// 16.33.5): `to` is whom she promised, none for the room, and `words` her words for it.
    NowUndone { to: Option<Person>, words: Words },
    /// Someone who turned to her, whose line she chose not to answer this time, and the thought that shows it (K69a, map
    /// 16.34.7): a misread decline is a record she can see. A line that asks nothing of her is not told.
    NotAnswered { who: Person, thought: Words },
    /// A close the commit refused: the promise stands as her record shows it (`status`, open or blocked), and why;
    /// `read` is the read keeping it needs, when it needs one.
    StillOpen { reason: StateRefusal, to: Option<Person>, words: Words, status: Status, read: Option<ReadName> },
    /// A draft she chose not to send (`unsent`, declined): it did not go out, and the thought the Interpreter cited as her
    /// choice is shown beside it, so a misread decline is a record she can see (map 16.26, 16.29.2).
    Declined { room: Option<String>, text: Words, thought: Words, reach: bool },
    /// A draft code did not send because someone asked her to hold what it carries there (`Held`, map 16.28.5): each who
    /// asked (K56).
    /// Their words are in her "Held for others" view, never here (map 16.29.3). `text` is her draft, kept only so that
    /// `settle` can check it against the receipts (K49); it is never rendered.
    HeldFor { room: Option<String>, askers: Vec<Person>, text: Words, reach: bool },
    /// Words of hers a receipt shows in a room a hold covers, from a draft code refused `Held` (K45): a broken hold, told
    /// so that a leak by any path is a record she sees, never an omission. Who asked; never the words.
    HoldBroken { room: String, askers: Vec<Person> },
    /// A read she performed (map 16.22.3): what, in code's words; never its content, which is in her view while the
    /// conversation lasts (K26), and no sentence about what she lacks.
    Read { what: ReadName },
    /// A read that returned nothing, and why, from code's table.
    ReadFailed { what: ReadName, failure: ReadFailure },
    /// A read she reached for that a rule or a cap refused, and why; what it was only when a cap refused it, since a
    /// read a rule refused was never resolved.
    ReadRefused { what: Option<ReadName>, why: ReadRefusal },
}

/// A record's text as a row's words, when it has any.
fn words_of(value: &Value) -> Option<Words> {
    words(value).map(Words::new)
}

/// A recorded read's request, named as a row names it.
fn read_name(value: &Value) -> Option<ReadName> {
    serde_json::from_value::<ReadRequest>(value.clone()).ok().map(|request| ReadName::of(&request))
}

/// What came of her last turn: what she is told, what she is not and why, and the lines that went out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    parts: Vec<Part>,
    /// What the record held that she is not told, and why: reported, never shown to her.
    pub omitted: Vec<String>,
    pub posted: Vec<Posted>,
    /// The held drafts a receipt shows in a room their hold covers (K45): told as `HoldBroken`, and reported here.
    pub hold_broken: Vec<String>,
}

fn words(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// Whether the record holds a receipt of anything having happened: a line that went out, or an edit the actuator answered.
fn has_receipts(record: &Value) -> bool {
    ["posted", "edited"].iter().any(|key| record[*key].as_array().is_some_and(|receipts| !receipts.is_empty()))
}

/// What came of the turn `record` records; None when there is no record. Each person a row names is named to the
/// Projector by `who_of` over `names`, from the id the record carries beside the name (K53). A record with nothing to tell (a chosen silence,
/// nothing drafted, nothing reached for) is an empty outcome, and no section is rendered from it.
///
/// The record is one of two shapes, never both (C3c, map 16.20.7): `failed`, when the turn sent nothing and broke off; or
/// the decision with its receipts, and `broke_after` naming the step when a later step broke. A record with both `failed`
/// and receipts is malformed: she is told nothing of it, and it is reported.
pub(crate) fn outcome_of(record: &Value, names: &Names) -> Option<Outcome> {
    if !record.is_object() {
        return None;
    }
    // A person by the record's name and the id beside it; a record with no id names someone she does not know.
    let person = |told: &Value, id: &Value| words(told).map(|told| Person::new(told, who_of(id.as_str().unwrap_or_default(), names)));
    let mut outcome = Outcome::default();
    let decision = &record["interpreter"];
    let failed = record.get("failed").is_some() || decision.get("failed").is_some();
    if failed && has_receipts(record) {
        outcome.omitted.push("a malformed record: it says the turn failed and carries receipts".to_owned());
        return Some(outcome);
    }
    if failed {
        outcome.parts.push(Part::Failed);
        return Some(outcome);
    }
    let room = words(&decision["room"]);
    // A draft refused as an echo is shown by no row: the echo's line quotes none of it, and a gap naming it quotes nothing.
    let echoes: Vec<&Value> = decision["refused"].as_array().into_iter().flatten().filter(|refusal| refusal["reason"] == "echo").map(|refusal| &refusal["draft"]).collect();
    // Each addition's draft, and the part that tells it when the actuator made it.
    let mut additions: Vec<(&Value, Option<usize>)> = Vec::new();
    let mut receipts: Vec<Posted> = Vec::new();
    for receipt in record["posted"].as_array().into_iter().flatten() {
        let (Some(event), Some(room), Some(text)) = (words(&receipt["event"]), words(&receipt["room"]), words(&receipt["text"])) else {
            outcome.omitted.push(format!("a receipt without its event, room or text: {receipt}"));
            continue;
        };
        let at_ms = receipt["at_ms"].as_u64().or_else(|| decision["at_ms"].as_u64());
        receipts.push(Posted { event, room, text, at_ms });
    }
    for line in decision["said"].as_array().into_iter().flatten() {
        let went = receipts.iter().any(|posted| Some(posted.room.as_str()) == line["room"].as_str() && Some(posted.text.as_str()) == line["text"].as_str());
        if !went {
            outcome.omitted.push(format!("a line said with no receipt that it went out: {}", line["text"]));
        }
    }
    // The row that tells each draft that did not go out, by its number (K63): a reach naming the draft is a clause of it.
    let mut rows: Vec<(&Value, usize)> = Vec::new();
    for refusal in decision["refused"].as_array().into_iter().flatten() {
        let at = outcome.parts.len();
        // `Used` and `Duplicate` are the Interpreter naming one draft, or one draft's words, twice: they are not told, as
        // `NoDraft` is not (they fall to the last arm, and are reported).
        match (serde_json::from_value::<Refusal>(refusal["reason"].clone()), words_of(&refusal["text"])) {
            (Ok(reason @ (Refusal::Echo | Refusal::OverLines | Refusal::NoRoom | Refusal::NotQuotable | Refusal::SecondAmend | Refusal::Undecided)), Some(text)) => {
                rows.push((&refusal["draft"], at));
                outcome.parts.push(Part::Refused { reason, room: room.clone(), text, reach: false });
            }
            (Ok(Refusal::NotAmendable), Some(added)) => {
                rows.push((&refusal["draft"], at));
                outcome.parts.push(Part::NotAmended { refusal: None, room: room.clone(), added, reach: false });
            }
            (Ok(reason @ (Refusal::Private | Refusal::SecondNote)), Some(_)) => outcome.parts.push(Part::NoteRefused(reason)),
            // A `Held` refusal is always told (K45), and rows with the same text once.
            (Ok(Refusal::Held), Some(text)) => match outcome.parts.iter().position(|part| matches!(part, Part::HeldFor { room: held, text: told, .. } if *held == room && *told == text)) {
                Some(told) => rows.push((&refusal["draft"], told)),
                None => {
                    let askers = refusal["holds"].as_array().into_iter().flatten().filter_map(|hold| person(&hold["who"], &hold["by_id"])).collect();
                    rows.push((&refusal["draft"], at));
                    outcome.parts.push(Part::HeldFor { room: room.clone(), askers, text, reach: false });
                }
            },
            _ => outcome.omitted.push(format!("a refusal she is not told ({}): {}", refusal["reason"], refusal["why"])),
        }
    }
    // An amendment is told by the actuator's receipt (`edited`: `{event, refusal}`), never by the decision alone.
    for amended in decision["amended"].as_array().into_iter().flatten() {
        let (Some(at), Some(added)) = (words(&amended["room"]), words_of(&amended["added"])) else {
            outcome.omitted.push(format!("an amendment without its room or words: {amended}"));
            continue;
        };
        let receipt = record["edited"].as_array().into_iter().flatten().find(|receipt| receipt["event"] == amended["event"]);
        let made = receipt.is_some_and(|receipt| receipt["refusal"].is_null());
        additions.push((&amended["draft"], made.then_some(outcome.parts.len())));
        match receipt.map(|receipt| (receipt["refusal"].is_null(), serde_json::from_value::<EditRefusal>(receipt["refusal"].clone()))) {
            Some((true, _)) => outcome.parts.push(Part::Amended { room: at, added, promise: false }),
            Some((false, Ok(refusal))) => outcome.parts.push(Part::NotAmended { refusal: Some(refusal), room: Some(at), added, reach: false }),
            Some((false, Err(_))) => outcome.omitted.push(format!("an amendment refused for a reason no table names: {}", receipt.map_or(Value::Null, |receipt| receipt["refusal"].clone()))),
            None => outcome.omitted.push(format!("an amendment with no receipt that it was made: {}", amended["added"])),
        }
    }
    // A reach that names a line which went out is a promise: the receipt says it reached the room, and she is told what
    // it promises (16.20.6). Each receipt is told once, as a promise or as said.
    let mut promised: Vec<usize> = Vec::new();
    // The reaches naming a draft that did not go out, told on that draft's row once every row is known (K63).
    let mut reaching: Vec<(&Value, Quote)> = Vec::new();
    for gap in decision["gaps"].as_array().into_iter().flatten() {
        let kind = serde_json::from_value::<GapKind>(gap["kind"].clone()).unwrap_or(GapKind::Unresolved);
        // A reach naming an addition's draft is a promise in that addition: told on the addition's row when the actuator
        // made it; when it did not, the row that says nothing changed tells it, and the promise is reported.
        if let Some((_, made)) = additions.iter().find(|(draft, _)| kind == GapKind::MissingAffordance && gap["from"] == "draft" && **draft == gap["draft"]) {
            match made {
                Some(at) => {
                    if let Part::Amended { promise, .. } = &mut outcome.parts[*at] {
                        *promise = true;
                    }
                }
                None => outcome.omitted.push(format!("a promise in an addition that was not made: {}", gap["words"])),
            }
            continue;
        }
        let quote = match (gap["from"].as_str(), words_of(&gap["words"])) {
            (Some("draft"), Some(_)) if echoes.contains(&&gap["draft"]) => Some(Quote::Sent),
            (Some("draft"), Some(text)) => Some(Quote::Wrote(text)),
            (Some("thought"), Some(text)) => Some(Quote::Thought(text)),
            _ => None,
        };
        let sent = match (&quote, words(&gap["words"])) {
            (Some(Quote::Wrote(_)), Some(text)) if kind == GapKind::MissingAffordance => (0..receipts.len()).find(|at| receipts[*at].text == text && !promised.contains(at)),
            _ => None,
        };
        // A promise in a line the decision said and no receipt shows went out: whether it reached the room is unknown, so
        // she is told neither that nothing happened nor that it did (I16.10), as the line itself is not told.
        let unreceipted = |text: &str| decision["said"].as_array().into_iter().flatten().any(|line| line["text"].as_str() == Some(text));
        match (quote, sent) {
            (_, Some(at)) => {
                promised.push(at);
                outcome.parts.push(Part::Promise { room: receipts[at].room.clone(), text: Words::new(receipts[at].text.clone()) });
            }
            (Some(Quote::Wrote(_)), None) if kind == GapKind::MissingAffordance && words(&gap["words"]).is_some_and(|text| unreceipted(&text)) => outcome.omitted.push(format!("a promise in a line said with no receipt that it went out: {}", gap["words"])),
            (Some(quote @ (Quote::Wrote(_) | Quote::Sent)), None) if kind == GapKind::MissingAffordance => reaching.push((&gap["draft"], quote)),
            (Some(quote), None) if kind != GapKind::Unresolved => {
                if matches!(quote, Quote::Wrote(_) | Quote::Sent) {
                    rows.push((&gap["draft"], outcome.parts.len()));
                }
                outcome.parts.push(Part::Gap { kind, room: room.clone(), quote, reach: false });
            }
            _ => outcome.omitted.push(format!("a gap she cannot be shown truly (kind {}, from {}): {}", gap["kind"], gap["from"], gap["quote"])),
        }
    }
    for (_, posted) in receipts.iter().enumerate().filter(|(at, _)| !promised.contains(at)) {
        outcome.parts.push(Part::Said { room: posted.room.clone(), text: Words::new(posted.text.clone()) });
    }
    // A note is recorded by the record that holds it: the turn's record is Self's inbox.
    for note in decision["suggestions"].as_array().into_iter().flatten() {
        match words_of(&note["text"]) {
            Some(text) => outcome.parts.push(Part::NoteLeft(text)),
            None => outcome.omitted.push(format!("a note without its words: {note}")),
        }
    }
    // What she read last wake, without its content: what she made of it is in her memories if her commit wrote one.
    for read in decision["reads"].as_array().into_iter().flatten() {
        match (read_name(&read["request"]), read["ok"].as_bool(), serde_json::from_value::<ReadFailure>(read["failure"].clone())) {
            (Some(what), Some(true), _) => outcome.parts.push(Part::Read { what }),
            (Some(what), Some(false), Ok(failure)) => outcome.parts.push(Part::ReadFailed { what, failure }),
            _ => outcome.omitted.push(format!("a read she cannot be told truly: {read}")),
        }
    }
    for refused in decision["read_refused"].as_array().into_iter().flatten() {
        match serde_json::from_value::<ReadRefusal>(refused["why"].clone()) {
            Ok(why) if why.told() => outcome.parts.push(Part::ReadRefused { what: read_name(&refused["request"]).filter(|_| why.names_what()), why }),
            Ok(_) => outcome.omitted.push(format!("a read refused for the Interpreter's fault, not hers: {refused}")),
            Err(_) => outcome.omitted.push(format!("a refused read she cannot be told truly: {refused}")),
        }
    }
    if let Some(text) = words_of(&decision["unfinished"]) {
        outcome.parts.push(Part::Unfinished { room: room.clone(), text, by_limit: false });
    }
    // Each draft the length limit cut off, told as that (Soul's R7 #10: every one, not only the first).
    for cut in decision["cut_by_cap"].as_array().into_iter().flatten().filter_map(words_of) {
        outcome.parts.push(Part::Unfinished { room: room.clone(), text: cut, by_limit: true });
    }
    // Each draft she chose not to send, told as not sent with the thought cited as her choice (map 16.26, 16.29.8); a
    // superseded one is not, since a later draft or later prose of hers stands in its place.
    for unsent in decision["unsent"].as_array().into_iter().flatten().filter(|unsent| unsent["how"] == "declined") {
        match (words_of(&unsent["words"]), words_of(&unsent["quote"])) {
            (Some(text), Some(thought)) => {
                rows.push((&unsent["draft"], outcome.parts.len()));
                outcome.parts.push(Part::Declined { room: room.clone(), text, thought, reach: false });
            }
            _ => outcome.omitted.push(format!("a declined draft without its words or its thought: {unsent}")),
        }
    }
    // One draft, one row (K63): a reach naming a draft some row tells is a clause of that row; one whose draft no row tells
    // (a superseded draft) is its own row.
    for (draft, quote) in reaching {
        match rows.iter().find(|(told, _)| **told == *draft) {
            Some((_, at)) => outcome.parts[*at].add_reach(),
            None => outcome.parts.push(Part::Gap { kind: GapKind::MissingAffordance, room: room.clone(), quote, reach: false }),
        }
    }
    // What the commit did with her promises (`commit::apply`): each close it applied, and each close it refused for a
    // reason she can be told. An open is told by the promise's own section from her next packet on.
    for done in record["committed"]["closed"].as_array().into_iter().flatten() {
        let (Ok(how), Some(words)) = (serde_json::from_value::<How>(done["how"].clone()), words_of(&done["entry"]["words"])) else {
            outcome.omitted.push(format!("a close without its kind or words: {done}"));
            continue;
        };
        // A promise to the room has no `to`.
        let to = done["entry"]["to"].as_str().and_then(|_| person(&done["to_name"], &done["entry"]["to"]));
        outcome.parts.push(Part::Closed { how, to, words, room: done["entry"]["room"].as_str().unwrap_or_default().to_owned(), by: person(&done["by"], &done["by_id"]) });
    }
    for refused in record["committed"]["refused"].as_array().into_iter().flatten() {
        let listed = decision["promises"].as_array().into_iter().flatten().find(|listed| listed["id"] == refused["proposal"]["promise"]);
        match (serde_json::from_value::<StateRefusal>(refused["reason"].clone()), listed) {
            (
                Ok(
                    reason @ (StateRefusal::DraftNotSent
                    | StateRefusal::BlockedNotKeepable
                    | StateRefusal::ReleaseNotByPromisee
                    | StateRefusal::ReleaseBeforePromise
                    | StateRefusal::CloseUnquoted
                    | StateRefusal::CloseContradicted
                    | StateRefusal::NeedsUnread
                    | StateRefusal::NeedsMalformed
                    | StateRefusal::NotWherePromised
                    | StateRefusal::OutsidePutChanged),
                ),
                Some(listed),
            ) if refused["proposal"]["kind"] == "promise_close" => {
                let read = match serde_json::from_value::<Needs>(listed["needs"].clone()) {
                    Ok(Needs::Read { request }) => Some(ReadName::of(&request)),
                    _ => None,
                };
                let status = if listed["status"] == "blocked" { Status::Blocked } else { Status::Open };
                let to = listed["to"].as_str().and_then(|_| person(&listed["to_name"], &listed["to"]));
                outcome.parts.push(Part::StillOpen { reason, to, words: Words::new(listed["words"].as_str().unwrap_or_default().to_owned()), status, read });
            }
            _ => outcome.omitted.push(format!("a state change the commit refused that she is not told ({}): {}", refused["reason"], refused["proposal"])),
        }
    }
    // Each act her line said she was doing now that nothing in her turn did (K61): the commit opened it as her promise, and
    // she is told so once, here; it is in her promises from her next packet on. Whom it is to is named as a line of theirs
    // listed to the Interpreter names them, else as the Projector would.
    for opened in record["committed"]["now_opened"].as_array().into_iter().flatten() {
        let Some(promised) = words_of(&opened["words"]) else {
            outcome.omitted.push(format!("a promise opened from an act stated as under way, without its words: {opened}"));
            continue;
        };
        let to = opened["to"].as_str().map(|id| {
            let listed = decision["lines"].as_array().into_iter().flatten().find(|line| line["sender"].as_str() == Some(id)).and_then(|line| words(&line["who"]));
            Person::new(listed.unwrap_or_else(|| who_of(id, names).to_string()), who_of(id, names))
        });
        outcome.parts.push(Part::NowUndone { to, words: promised });
    }
    // Each line said to her that she chose not to answer this time, with the thought that shows it (K69a): whom it was from
    // is named as the line's own listing names them, else as the Projector would. One whose line asks nothing of her has
    // no quote, and is not told.
    for declined in decision["no_answer"].as_array().into_iter().flatten() {
        let Some(thought) = words_of(&declined["quote"]) else { continue };
        let id = declined["sender"].as_str().unwrap_or_default();
        let listed = decision["lines"].as_array().into_iter().flatten().find(|line| line["id"] == declined["line"]).and_then(|line| words(&line["who"]));
        outcome.parts.push(Part::NotAnswered { who: Person::new(listed.unwrap_or_else(|| who_of(id, names).to_string()), who_of(id, names)), thought });
    }
    if words(&record["broke_after"]).is_some() {
        outcome.parts.push(Part::BrokeAfter { room });
    }
    settle(&mut outcome, &receipts, record);
    outcome.parts.sort_by_key(Part::rank);
    outcome.posted = receipts;
    Some(outcome)
}

/// The one owner of "reached" (K49, I16.10): every row that says words of hers did not reach a room is checked against
/// the receipts, by the row's own room and text, here and nowhere else. A posted line there, or an addition there whose
/// `edited` receipt has no refusal, means her words reached it, so the row would be false: it is omitted and reported,
/// except a held draft, which is told as a broken hold (K45) and reported. Rows that are receipts (`Said`, `Promise`,
/// `Amended`) are untouched.
fn settle(outcome: &mut Outcome, receipts: &[Posted], record: &Value) {
    let added = |room: &str, text: &Words| {
        record["interpreter"]["amended"].as_array().into_iter().flatten().any(|amended| {
            amended["room"].as_str() == Some(room) && amended["added"].as_str().is_some_and(|added| text.is(added)) && record["edited"].as_array().into_iter().flatten().any(|receipt| receipt["event"] == amended["event"] && receipt["refusal"].is_null())
        })
    };
    let reached = |room: &str, text: &Words| receipts.iter().any(|posted| posted.room == room && text.is(&posted.text)) || added(room, text);
    for part in std::mem::take(&mut outcome.parts) {
        let Some((room, text)) = part.own_words().and_then(|(room, text)| room.filter(|room| reached(room, text)).map(|room| (room.to_owned(), Form::Report.words(text).unwrap_or_default()))) else {
            outcome.parts.push(part);
            continue;
        };
        match part {
            Part::HeldFor { askers, .. } => {
                outcome.hold_broken.push(format!("{room}: {text}"));
                outcome.parts.push(Part::HoldBroken { room, askers });
            }
            part => outcome.omitted.push(format!("a {} of words a receipt shows reached {room}: {text}", part.row())),
        }
    }
}

/// Each person in `people`, in this form, as one name: "A", "A and B", "A, B and C"; someone, when the record names no one.
fn named(form: Form, people: &[Person]) -> String {
    let names: Vec<String> = people.iter().map(|person| form.person(person)).collect();
    match names.split_last() {
        None => "someone".to_owned(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// The lines one turn may say, in words.
fn lines_word() -> String {
    match MAX_LINES {
        1 => "one line".into(),
        2 => "two lines".into(),
        3 => "three lines".into(),
        n => format!("{n} lines"),
    }
}

impl Part {
    /// Whether a reach she cannot do names this row's draft (K63).
    fn reaches(&self) -> bool {
        match self {
            Self::Refused { reach, .. } | Self::Gap { reach, .. } | Self::NotAmended { reach, .. } | Self::Declined { reach, .. } | Self::HeldFor { reach, .. } => *reach,
            _ => false,
        }
    }

    /// Tells this draft's row that a reach she cannot do names it (K63).
    fn add_reach(&mut self) {
        if let Self::Refused { reach, .. } | Self::Gap { reach, .. } | Self::NotAmended { reach, .. } | Self::Declined { reach, .. } | Self::HeldFor { reach, .. } = self {
            *reach = true;
        }
    }

    /// The words of hers this row says did not reach its room, and that room (K49): what `settle` checks against the
    /// receipts. None for a row that is a receipt, or that carries no words of hers.
    fn own_words(&self) -> Option<(Option<&str>, &Words)> {
        match self {
            Self::Refused { room, text, .. } | Self::Unfinished { room, text, .. } | Self::Declined { room, text, .. } | Self::HeldFor { room, text, .. } => Some((room.as_deref(), text)),
            Self::Gap { room, quote: Quote::Wrote(text), .. } => Some((room.as_deref(), text)),
            Self::NotAmended { room, added, .. } => Some((room.as_deref(), added)),
            _ => None,
        }
    }

    /// The row's kind, as the report names it.
    fn row(&self) -> &'static str {
        match self {
            Self::Refused { .. } => "refused line",
            Self::Gap { .. } => "gap",
            Self::Unfinished { .. } => "unfinished draft",
            Self::Declined { .. } => "declined draft",
            Self::HeldFor { .. } => "held draft",
            Self::NotAmended { .. } => "unmade addition",
            _ => "row",
        }
    }

    /// Where the part falls in what she is told (16.20.5): what broke, then what did not happen, then promises, then what
    /// reached the room, then a later step that broke.
    fn rank(&self) -> u8 {
        match self {
            Self::Failed => 0,
            Self::Refused { .. } | Self::Gap { .. } | Self::Unfinished { .. } | Self::Declined { .. } | Self::HeldFor { .. } | Self::HoldBroken { .. } | Self::NotAmended { .. } | Self::NoteRefused(_) | Self::NowUndone { .. } | Self::NotAnswered { .. } | Self::StillOpen { .. } | Self::ReadFailed { .. } | Self::ReadRefused { .. } => 1,
            Self::Promise { .. } | Self::Amended { promise: true, .. } => 2,
            Self::Said { .. } | Self::Amended { .. } | Self::NoteLeft(_) | Self::Closed { .. } | Self::Read { .. } => 3,
            Self::BrokeAfter { .. } => 4,
        }
    }

    /// What reached the room, from the part's receipt alone (16.20.5, I16.10): "{Room} has …" only where a receipt says a
    /// line went out or was added to, a note only where the record holds it, and otherwise what reached no one. No other
    /// clause of a line says what reached the room. Each slot of words is the form's (K46): her words verbatim (`Told`), or
    /// None and the row's sentence without them (`Event`). Each row writes both, so no sentence has a second author (map
    /// 16.29.10).
    fn reached(&self, her: Forms, form: Form) -> String {
        let Forms { subj, cap_subj, obj, poss, be, .. } = her;
        let place = |room: &Option<String>| room.clone().unwrap_or_else(|| "the room".to_owned());
        // Whom a promise was to, the room when no one; who asked or let her off, someone when the record names no one.
        let to = |to: &Option<Person>| to.as_ref().map_or_else(|| "the room".to_owned(), |to| form.person(to));
        let who = |who: &Option<Person>| who.as_ref().map_or_else(|| "someone".to_owned(), |who| form.person(who));
        match self {
            Self::Said { room, text } | Self::Promise { room, text } => match form.words(text) {
                Some(quote) => format!("{} has, from {obj}: {quote}.", capitalized(room)),
                None => format!("{} has a line from {obj}.", capitalized(room)),
            },
            Self::Amended { room, added, .. } => match form.words(added) {
                Some(quote) => format!("{} has {poss} line, now ending with: {quote}.", capitalized(room)),
                None => format!("{} has {poss} line, now added to.", capitalized(room)),
            },
            Self::NoteLeft(text) => match form.words(text) {
                Some(quote) => format!("{cap_subj} left Self a note: {quote}."),
                None => format!("{cap_subj} left Self a note."),
            },
            Self::Refused { reason: Refusal::Echo, room, .. } | Self::Gap { kind: GapKind::Unwritten | GapKind::Unresolved, room, .. } => format!("Nothing reached {}.", place(room)),
            Self::Refused { reason: Refusal::NoRoom, .. } => "Nothing reached anyone.".to_owned(),
            Self::Refused { room, .. } | Self::Unfinished { room, .. } | Self::Declined { room, .. } | Self::HeldFor { room, .. } => format!("Nothing of this reached {}:", place(room)),
            Self::Gap { kind: GapKind::Addressee | GapKind::Elsewhere, .. } => "Nothing reached anyone.".to_owned(),
            Self::Gap { kind: GapKind::MissingAffordance, .. } => "Nothing happened.".to_owned(),
            Self::NotAmended { refusal: None, room, .. } => format!("Nothing changed, and nothing reached {}:", place(room)),
            Self::NotAmended { refusal: Some(_), room, .. } => format!("Nothing changed in {}:", place(room)),
            Self::HoldBroken { room, askers } => format!("{} has words {subj} wrote that {} asked {obj} to hold there.", capitalized(room), named(form, askers)),
            Self::NoteRefused(Refusal::SecondNote) => "No second note was left:".to_owned(),
            Self::NoteRefused(_) => "No note was left:".to_owned(),
            Self::Failed => format!("Nothing reached the room, and nothing {subj} meant last time happened:"),
            Self::BrokeAfter { room } => format!("Nothing more reached {}:", place(room)),
            Self::Closed { how: How::Released, by, to: promisee, words, .. } => match form.words(words) {
                Some(quote) => format!("{} let {obj} off {poss} promise: {quote}.", who(by)),
                None => format!("{} let {obj} off {poss} promise to {}.", who(by), to(promisee)),
            },
            Self::Closed { to: promisee, words, .. } => match form.words(words) {
                Some(quote) => format!("{} promise to {}, {quote}, is closed:", capitalized(poss), to(promisee)),
                None => format!("{} promise to {} is closed:", capitalized(poss), to(promisee)),
            },
            Self::NowUndone { .. } => format!("{cap_subj} said {subj} {} doing it now, and nothing in {poss} turn did it;", if be == "is" { "was" } else { "were" }),
            Self::NotAnswered { who, .. } => format!("{} turned to {obj}, and {subj} chose not to answer this time.", capitalized(&form.person(who))),
            Self::StillOpen { to: promisee, words, status, .. } => match form.words(words) {
                Some(quote) => format!("{} record still shows {poss} promise to {}, {quote}, {status}:", capitalized(poss), to(promisee)),
                None => format!("{} record still shows {poss} promise to {} as {status}:", capitalized(poss), to(promisee)),
            },
            Self::Read { what } => format!("{cap_subj} read {}.", form.read(what, her)),
            Self::ReadFailed { what, .. } => format!("{cap_subj} reached for {} and could not read it:", form.read(what, her)),
            Self::ReadRefused { what: Some(what), why: ReadRefusal::InView } => format!("{cap_subj} already read {} earlier in this conversation.", form.read(what, her)),
            Self::ReadRefused { what: Some(what), why: ReadRefusal::InViewNotFound } => format!("{cap_subj} already looked for {} earlier in this conversation, and it was not there.", form.read(what, her)),
            Self::ReadRefused { what: Some(what), .. } => format!("{cap_subj} reached for {} and it was not read:", form.read(what, her)),
            Self::ReadRefused { what: None, .. } => format!("{cap_subj} reached for something to read and it was not read:"),
        }
    }

    /// Why, and what will not happen by itself (16.20.5), from the part's typed reason: never a word about what reached
    /// the room, which is `reached`'s alone. A quote clause is the told form's only; the event form drops it whole.
    fn rest(&self, her: Forms, form: Form) -> String {
        let Forms { subj, cap_subj, obj, poss, has, s, .. } = her;
        // Her words as a clause of their own, with its leading space; nothing in the event form. A draft that did not go out
        // is one she had drafted, never one she wrote (K63): the words cannot read as sent.
        let shown = |quote: &Quote| match quote {
            Quote::Wrote(text) => form.words(text).map(|quote| format!(" {cap_subj} had drafted: {quote}.")).unwrap_or_default(),
            Quote::Thought(text) => form.words(text).map(|quote| format!(" In {poss} thought: {quote}.")).unwrap_or_default(),
            Quote::Sent => format!(" What {subj} wrote was mostly the words {subj} had just been sent."),
        };
        // A reach she cannot do that names this row's draft (K63): a clause of the row, before her words.
        let reach = if self.reaches() { format!(" It reaches for something {subj} {has} no way to do from here.") } else { String::new() };
        let drafted = |text: &Words| format!("{reach}{}", shown(&Quote::Wrote(text.clone())));
        // A draft gap's sentence, then the draft as drafted; a passage of her thought is shown as her thought.
        let after = |sentence: String, quote: &Quote| match quote {
            Quote::Wrote(text) => format!(" {sentence}.{}", drafted(text)),
            Quote::Thought(_) | Quote::Sent => format!(" {sentence}.{reach}{}", shown(quote)),
        };
        match self {
            Self::Said { .. } => String::new(),
            Self::Amended { promise: false, .. } => " The rest of the line is as it was.".to_owned(),
            Self::Amended { promise: true, .. } => format!(" The rest of the line is as it was. What {subj} added promises something {subj} {has} no way to do, now or later, and it will not happen by itself."),
            Self::Promise { .. } => format!(" It promises something {subj} {has} no way to do, now or later, and it will not happen by itself. The line stands as {subj} wrote it; {subj} can add to it."),
            Self::NoteLeft(_) => format!(" It waits in Self's inbox until Self reads it; nothing tells {obj} when, and nothing in it happens by itself."),
            Self::Refused { reason: Refusal::Echo, .. } => format!(" What {subj} wrote was mostly the words {subj} had just been sent, so none of it was sent.{reach}"),
            Self::Refused { reason: Refusal::NoRoom, text, .. } => format!(" That turn had no room for {obj} to speak in, so it was not sent.{}", drafted(text)),
            Self::Refused { reason: Refusal::NotQuotable, text, .. } => format!(" the line {subj} meant to reply to is not one {subj} can reply to here.{}", drafted(text)),
            // Code's own reason, as the report says it (map 16.29.8): her words did not reach where she meant them.
            Self::Refused { reason: Refusal::SecondAmend, text, .. } => format!(" {}.{}", Refusal::SecondAmend.why(), drafted(text)),
            // A draft whose fate the Interpreter never settled (K48): code's words, then hers.
            Self::Refused { reason: Refusal::Undecided, text, .. } => format!(" {}, so it was not sent.{}", Refusal::Undecided.why(), drafted(text)),
            Self::Refused { text, .. } => format!(" {subj} had already sent {} that turn.{}", lines_word(), drafted(text)),
            Self::Gap { kind: GapKind::Addressee, quote, .. } => after(format!("{cap_subj} meant to send this and it was unclear to whom"), quote),
            Self::Gap { kind: GapKind::Elsewhere, quote, .. } => after(format!("{cap_subj} meant this for another room or another time, and nothing carries it there; it arrives only if {subj} send{s} it there"), quote),
            // A draft she had drafted ends the row (K63); a passage of her thought stands beside the reach.
            Self::Gap { kind: GapKind::MissingAffordance, quote: quote @ Quote::Wrote(_), .. } => format!(" {cap_subj} reached for something {subj} {has} no way to do from here, now or later, and it will not happen by itself. That {subj} wanted it is kept in {poss} record; no one has taken it up.{}", shown(quote)),
            Self::Gap { kind: GapKind::MissingAffordance, quote, .. } => format!(" {cap_subj} reached for something {subj} {has} no way to do from here, now or later, and it will not happen by itself.{} That {subj} wanted it is kept in {poss} record; no one has taken it up.", shown(quote)),
            Self::Gap { quote, .. } => format!(" {cap_subj} meant to say something and wrote no words to send.{}", shown(quote)),
            Self::Unfinished { text, by_limit: false, .. } => format!(" the turn ended before {subj} finished writing it.{}", drafted(text)),
            Self::Unfinished { text, by_limit: true, .. } => format!(" the length limit cut it before {subj} finished writing it.{}", drafted(text)),
            Self::Declined { text, thought, .. } => format!(" {subj} chose not to send it.{}{}", shown(&Quote::Thought(thought.clone())), drafted(text)),
            Self::HeldFor { askers, .. } => format!(" {} asked {obj} to hold it, and it was not sent.{reach}", named(form, askers)),
            Self::HoldBroken { .. } => String::new(),
            Self::NotAmended { refusal: None, added, .. } => format!(" the line {subj} meant to add to is not one {subj} can add to here.{}", drafted(added)),
            Self::NotAmended { refusal: Some(refusal), added, .. } => {
                let why = match refusal {
                    EditRefusal::NotFound => "the line is gone.".to_owned(),
                    EditRefusal::NotHers => format!("the line is not {poss}."),
                    EditRefusal::TooLong => "the line would be too long.".to_owned(),
                };
                format!(" {why}{}", drafted(added))
            }
            Self::NoteRefused(Refusal::SecondNote) => " one a turn.".to_owned(),
            Self::NoteRefused(_) => format!(" it carried something {subj} may not pass on."),
            Self::Failed => format!(" the turn broke off, not by {poss} choice."),
            Self::Closed { how: How::Kept, .. } => format!(" {subj} kept it."),
            Self::Closed { how: How::Withdrawn, room, .. } => format!(" {subj} withdrew it in {room}."),
            Self::Closed { how: How::Released, .. } => " It is closed.".to_owned(),
            Self::NotAnswered { thought, .. } => shown(&Quote::Thought(thought.clone())),
            Self::NowUndone { to: promisee, words } => {
                let to = promisee.as_ref().map_or_else(|| "the room".to_owned(), |to| form.person(to));
                match form.words(words) {
                    Some(quote) => format!(" it is open as {poss} promise to {to}: {quote}."),
                    None => format!(" it is open as {poss} promise to {to}."),
                }
            }
            Self::StillOpen { reason: StateRefusal::DraftNotSent, .. } => format!(" what {subj} meant to close it with did not go out."),
            Self::StillOpen { reason: StateRefusal::BlockedNotKeepable, .. } => format!(" {subj} {has} no way to do it, so it was not kept."),
            Self::StillOpen { reason: StateRefusal::ReleaseNotByPromisee, .. } => format!(" the line read as letting {obj} off it was not from the person {subj} promised."),
            Self::StillOpen { reason: StateRefusal::ReleaseBeforePromise, .. } => format!(" the line read as letting {obj} off it came before {subj} made it."),
            Self::StillOpen { reason: StateRefusal::CloseContradicted, .. } => format!(" {poss} own thought held it as still owed, so it was not closed."),
            Self::StillOpen { reason: StateRefusal::CloseUnquoted, .. } => format!(" no words of {poss} own thought that turn, outside what {subj} wrote to send, took the close up, so it was not closed."),
            Self::StillOpen { reason: StateRefusal::NeedsUnread, read, .. } => match read {
                Some(read) if read.search() => format!(" keeping it needs {obj} to read what {} finds, and a search reads none of what it finds, so it was not kept.", form.read(read, her)),
                Some(read) => format!(" keeping it needs {obj} to read {}, and no read of it had come back to {obj} before {subj} wrote that line, so it was not kept.", form.read(read, her)),
                None => format!(" keeping it needs a read, and none had come back to {obj} before {subj} wrote that line, so it was not kept."),
            },
            Self::StillOpen { reason: StateRefusal::NeedsMalformed, .. } => format!(" what keeping it needs was never recorded plainly, so it cannot be kept; {subj} can withdraw it."),
            Self::StillOpen { reason: StateRefusal::NotWherePromised, .. } => format!(" what {subj} said to close it was not where the person {subj} promised could read it."),
            Self::StillOpen { .. } => format!(" it was changed outside {poss} turn, and stands as it was changed."),
            Self::BrokeAfter { .. } => format!(" the rest of that turn broke off, not by {poss} choice."),
            Self::Read { .. } => String::new(),
            Self::ReadFailed { failure, .. } => format!(" {}.", failure.words()),
            Self::ReadRefused { what: Some(_), why: ReadRefusal::InView | ReadRefusal::InViewNotFound } => String::new(),
            Self::ReadRefused { why, .. } => format!(" {}.", why.words(her)),
        }
    }

    /// The Persona's form (map 16.29.10): what reached the room, then why and what will not happen by itself, every quote
    /// of hers verbatim, held to `quote_max` bytes. She reads it in her view, which I16.7 does not bind: she already reads
    /// every word said to her.
    fn told(&self, her: Forms, quote_max: usize) -> String {
        let form = Form::Told(quote_max);
        format!("- {}{}", self.reached(her, form), self.rest(her, form))
    }

    /// The Projector's form (map 16.29.10): the same row with its quote clauses removed, as code's sentence. It carries no
    /// quoted text, so no one's words reach the Projector through her outcome (I16.7, by type, K46): `Form::Event` reads
    /// no `Words`, and names a read by its phrase, a repo or campaign only when it is in her `domain`.
    fn event(&self, her: Forms, domain: &[String]) -> String {
        let form = Form::Event(domain);
        format!("- {}{}", self.reached(her, form), self.rest(her, form))
    }
}

impl Outcome {
    /// How many lines she is told: none for a chosen silence.
    pub(crate) fn len(&self) -> usize {
        self.parts.len()
    }

    /// The `at`th line in the Persona's form, its quotes held to `quote_max` bytes.
    pub(crate) fn told(&self, at: usize, her: Forms, quote_max: usize) -> String {
        self.parts[at].told(her, quote_max)
    }

    /// The `at`th line in the Projector's form: no words, and a read named only by its kind and, when it is in her
    /// `domain` (repo and campaign names), its name.
    pub(crate) fn event(&self, at: usize, her: Forms, domain: &[String]) -> String {
        self.parts[at].event(her, domain)
    }

    /// Every line she is told, whole: the report's.
    pub(crate) fn lines(&self, her: Forms) -> Vec<String> {
        (0..self.len()).map(|at| self.told(at, her, usize::MAX)).collect()
    }
}

#[cfg(test)]
mod tests;
