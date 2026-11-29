//! What came of her last turn (map 16.16, as amended by 16.19 and 16.20): what she meant to do, and what happened, which
//! she finds out only now. She acts only by intent in her prose; the Interpreter and the actuator turn it into effects she
//! never sees, so her next packet opens with them, first and under its own guard (`select`).
//!
//! `outcome_of` derives it from one turn's record, and nothing else writes it: no persona-state field, no file. The
//! record is the Interpreter's decision unchanged under `interpreter`, with
//! the actuator's receipts beside it (`posted`, each line that went out as `{event, room, text}`; `edited`;
//! `refused_sends`, each said line the actuator refused, as `{room, text, refusal}`) and
//! `broke_after` when a later step broke. A turn that failed decided nothing and has no outcome: it is told as an untold item (`turn::untold`). The simulator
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
//! search words. No row names a person: what she promised, held or owes is not a row (map 16.35).
//!
//! Which of her drafts did not go out is derived here, from the decision's `drafts` and what became of each (map
//! 16.35.6): a draft no act, refusal or addressee or elsewhere gap tells is told plainly as one that did not go out
//! (`Part::Unsent`), with no reason of anyone's, and `settle` checks it against the receipts as every such row is. A said
//! line the actuator refused is told by the same row (T6).

use serde_json::Value;

use self::form::{Form, ReadName, Words};
use serde::Deserialize;
use super::read::{ReadFailure, ReadRefusal, ReadRequest};
use super::select::{Forms, capitalized};

/// The most lines she says in one turn: what a record with a said line shows (`Part::reached`).
pub(crate) const MAX_LINES: usize = 2;

/// Why a draft she had cited was kept back, typed: the record's `refused[].reason`. Her next packet is keyed by it, never by text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    NoRoom,
    NoDraft,
    Used,
    Duplicate,
    Echo,
    OverLines,
    NotAmendable,
    NotQuotable,
    SecondAmend,
    SecondNote,
    Private,
}

impl Refusal {
    pub(crate) fn why(self) -> &'static str {
        match self {
            Self::NoRoom => "the turn has no room to speak in",
            Self::NoDraft => "it names no draft she set down",
            Self::Used => "a draft goes out once, and it already went out this turn",
            Self::Duplicate => "the same words already went out this turn",
            Self::Echo => "mostly words she heard: an echo, not her speech",
            Self::OverLines => "past the lines one turn may say",
            Self::NotAmendable => "it names no line of hers she may add to here",
            Self::NotQuotable => "it replies to no line she may reply to here",
            Self::SecondAmend => "one amendment a turn",
            Self::SecondNote => "one note to Self a turn",
            Self::Private => "it carries something she may not pass on",
        }
    }
}

/// What a gap is, typed from a record's `gaps[].kind`: words she meant and did not send, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GapKind {
    Addressee,
    Elsewhere,
    MissingAffordance,
    Unwritten,
    Unresolved,
}

/// Her words in a row, and the forms a row is rendered in (K46). The text a `Words` holds is private to this module, so
/// nothing outside it can format one: a row's sentence asks its `Form` for each slot, and the event form answers none.
mod form {
    use super::super::read::ReadRequest;
    use super::super::select::{Forms, clip, spoken};

    /// Words of a record's text: a draft, a line, a passage of her thought. No `Display`, `Deref`,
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

        /// A person's name in this form: the told and reported forms name them, the event form names no one.
        pub(super) fn name(&self, who: &str) -> Option<String> {
            match self {
                Self::Told(_) | Self::Report => Some(who.to_owned()),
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

/// A line of hers that went out, as the actuator's receipt names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Posted {
    /// The actuator's handle on the line: the mouth's event id live, the line's index in the simulated room.
    pub event: String,
    pub room: String,
    pub text: String,
    /// When it went out, in ms: the receipt's own time, else the decision's (`at_ms`); none when the record has neither.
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

/// Why the actuator did not change a line she meant to add to (B1's refusals; the simulated room's too).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum EditRefusal {
    NotFound,
    NotHers,
    TooLong,
    /// The mouth carries no edit (map 16.36.2, item 7): a line said there stays as it went.
    NoEditAtTheMouth,
}

/// One thing that came of her last turn, by its typed reason. A part that reached the room carries the receipt that says
/// so (`Said`, `SaidUnbacked`, `Amended`; a note's receipt is the record that holds it); every other part names the room that
/// nothing reached, when the record names one.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    /// A posted receipt.
    Said { room: String, text: Words },
    /// A posted receipt whose line says she will do something her body cannot: a `missing_affordance` gap naming it
    /// (16.20.6, `persona-unbacked-intent-say-then-amend`), the say-then-amend row.
    SaidUnbacked { room: String, text: Words },
    /// `reach`, on this row and the other rows of a draft that did not go out: a `missing_affordance` gap names the draft,
    /// told as a clause of this row (K63), never as a row of its own.
    Refused { reason: Refusal, room: Option<String>, text: Words, reach: bool },
    Gap { kind: GapKind, room: Option<String>, quote: Quote, reach: bool },
    /// A draft she did not finish: the turn ended first, or the length limit cut it (`by_limit`, Soul's R6).
    Unfinished { room: Option<String>, text: Words, by_limit: bool },
    /// A draft of hers that did not go out (map 16.35.6), derived by code: no receipt, refusal or addressee or elsewhere gap
    /// tells it, it was neither said, added nor left for Self, and it is no unfinished draft; or a line she said that the
    /// actuator refused (`refused_sends`, T6). No label says why: she knows her own reason. `reach` as on `Refused`.
    Unsent { room: Option<String>, text: Words, reach: bool },
    /// A line of hers whose send got no answer within the time the homeserver remembers it: it may or may not have gone out (derived
    /// from the trace's `unknown_sends`, never from the room's tail).
    Unknown { room: Option<String>, text: Words },
    /// An edited receipt with no refusal: her words were added after a line of hers; `unbacked` when a
    /// `missing_affordance` gap names the addition's draft (map 16.21).
    Amended { room: String, added: Words, unbacked: bool },
    /// An addition that changed nothing: refused by code (None) or by the actuator.
    NotAmended { refusal: Option<EditRefusal>, room: Option<String>, added: Words, reach: bool },
    /// A note to Self, recorded in her turn's record: never claimed read.
    NoteLeft(Words),
    /// A note not left: private, or a second one.
    NoteRefused(Refusal),
    Failed,
    /// Her state after the turn was put and refused twice: what she meant to keep from that turn was not kept (the drain's
    /// `put_refused`).
    NotKept,
    /// A waking line whose turn failed twice, acked past with no third try (the drain's `set_aside`): told by the room it was
    /// in and, when the record names them, whose line it was and its words.
    SetAside { room: Option<String>, line: Option<(String, Words)> },
    /// Receipts went out, and a later step of the turn broke (C3c's `broke_after`, 16.20.7).
    BrokeAfter { room: Option<String> },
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
}

fn words(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// What came of the turn `record` records; None when there is no record. A record with nothing to tell (a chosen silence,
/// nothing drafted, nothing reached for) is an empty outcome, and no section is rendered from it.
///
/// The record is the decision with its receipts, and `broke_after` naming the step when a later step broke; a failed turn is no record of this
/// shape (it is the `failed` untold item), and a record with no decision tells only what her trace holds untold.
pub(crate) fn outcome_of(record: &Value) -> Option<Outcome> {
    if !record.is_object() {
        return None;
    }
    let mut outcome = Outcome::default();
    let decision = &record["interpreter"];
    // What her trace holds that she has not been told, whatever record holds it (`turn::untold`, the one derivation): a send that may or may not
    // have gone out, a send refused or never made, a line set aside, a put refused. No other place tells these.
    // Where each refused send is told, so a reach naming its draft is a clause of that row (K63).
    let mut refused_at: Vec<(&Value, usize)> = Vec::new();
    for item in record["untold"].as_array().into_iter().flatten() {
        let room = words(&item["room"]);
        if item["kind"] == "refused" {
            refused_at.push((item, outcome.parts.len()));
        }
        match (item["kind"].as_str(), words_of(&item["text"])) {
            (Some("unknown"), Some(text)) => outcome.parts.push(Part::Unknown { room, text }),
            (Some("refused"), Some(text)) => outcome.parts.push(Part::Unsent { room, text, reach: false }),
            (Some("set_aside"), text) => outcome.parts.push(Part::SetAside { room, line: words(&item["sender"]).zip(text) }),
            (Some("not_kept"), _) => outcome.parts.push(Part::NotKept),
            (Some("failed"), _) => outcome.parts.push(Part::Failed),
            _ => outcome.omitted.push(format!("an untold item she cannot be told truly: {item}")),
        }
    }
    // A record with no decision (the carrier of what a trace holds untold when no real turn of hers has been) tells only its untold rows.
    if decision.is_null() {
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
    // The row that tells each draft that did not go out, by its number (K63): a reach naming the draft is a clause of it.
    let mut rows: Vec<(&Value, usize)> = Vec::new();
    // A said line is told by its receipt; one the actuator refused (T6) or left unknown by `untold`, from the record that settled it; one with
    // none of these is not told, and reported.
    let settled_in = |field: &str, line: &Value| record[field].as_array().into_iter().flatten().any(|sent| sent["room"] == line["room"] && sent["text"] == line["text"]);
    let refused_send = |line: &Value| settled_in("refused_sends", line);
    let settled_send = |line: &Value| refused_send(line) || settled_in("unknown_sends", line);
    for line in decision["said"].as_array().into_iter().flatten() {
        let went = receipts.iter().any(|posted| Some(posted.room.as_str()) == line["room"].as_str() && Some(posted.text.as_str()) == line["text"].as_str());
        match (went, words_of(&line["text"])) {
            (true, _) => {}
            (false, _) if settled_send(line) => {
                if let Some((_, at)) = refused_at.iter().find(|(item, _)| item["room"] == line["room"] && item["text"] == line["text"]) {
                    rows.push((&line["rests_on"]["draft"], *at));
                }
            }
            (false, _) => outcome.omitted.push(format!("a line said with no receipt that it went out: {}", line["text"])),
        }
    }
    for refusal in decision["refused"].as_array().into_iter().flatten() {
        let at = outcome.parts.len();
        // `Used` and `Duplicate` are the Interpreter naming one draft, or one draft's words, twice: they are not told, as
        // `NoDraft` is not (they fall to the last arm, and are reported).
        match (serde_json::from_value::<Refusal>(refusal["reason"].clone()), words_of(&refusal["text"])) {
            (Ok(reason @ (Refusal::Echo | Refusal::OverLines | Refusal::NoRoom | Refusal::NotQuotable | Refusal::SecondAmend)), Some(text)) => {
                rows.push((&refusal["draft"], at));
                outcome.parts.push(Part::Refused { reason, room: room.clone(), text, reach: false });
            }
            (Ok(Refusal::NotAmendable), Some(added)) => {
                rows.push((&refusal["draft"], at));
                outcome.parts.push(Part::NotAmended { refusal: None, room: room.clone(), added, reach: false });
            }
            (Ok(reason @ (Refusal::Private | Refusal::SecondNote)), Some(_)) => outcome.parts.push(Part::NoteRefused(reason)),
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
            Some((true, _)) => outcome.parts.push(Part::Amended { room: at, added, unbacked: false }),
            Some((false, Ok(refusal))) => outcome.parts.push(Part::NotAmended { refusal: Some(refusal), room: Some(at), added, reach: false }),
            Some((false, Err(_))) => outcome.omitted.push(format!("an amendment refused for a reason no table names: {}", receipt.map_or(Value::Null, |receipt| receipt["refusal"].clone()))),
            None => outcome.omitted.push(format!("an amendment with no receipt that it was made: {}", amended["added"])),
        }
    }
    // A reach that names a line which went out is the say-then-amend row: the receipt says it reached the room, and she is
    // told it reaches for what her body cannot do (16.20.6). Each receipt is told once, as unbacked or as said.
    let mut unbacked: Vec<usize> = Vec::new();
    // The reaches naming a draft that did not go out, told on that draft's row once every row is known (K63).
    let mut reaching: Vec<(&Value, Quote)> = Vec::new();
    for gap in decision["gaps"].as_array().into_iter().flatten() {
        let kind = serde_json::from_value::<GapKind>(gap["kind"].clone()).unwrap_or(GapKind::Unresolved);
        // A reach naming an addition's draft is unbacked intent in that addition: told on the addition's row when the
        // actuator made it; when it did not, the row that says nothing changed tells it, and the reach is reported.
        if let Some((_, made)) = additions.iter().find(|(draft, _)| kind == GapKind::MissingAffordance && gap["from"] == "draft" && **draft == gap["draft"]) {
            match made {
                Some(at) => {
                    if let Part::Amended { unbacked, .. } = &mut outcome.parts[*at] {
                        *unbacked = true;
                    }
                }
                None => outcome.omitted.push(format!("a reach in an addition that was not made: {}", gap["words"])),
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
            (Some(Quote::Wrote(_)), Some(text)) if kind == GapKind::MissingAffordance => (0..receipts.len()).find(|at| receipts[*at].text == text && !unbacked.contains(at)),
            _ => None,
        };
        // A reach in a line the decision said and no receipt shows went out: whether it reached the room is unknown, so
        // she is told neither that nothing happened nor that it did (I16.10), as the line itself is not told.
        let unreceipted = |text: &str| decision["said"].as_array().into_iter().flatten().any(|line| line["text"].as_str() == Some(text) && !refused_send(line));
        match (quote, sent) {
            (_, Some(at)) => {
                unbacked.push(at);
                outcome.parts.push(Part::SaidUnbacked { room: receipts[at].room.clone(), text: Words::new(receipts[at].text.clone()) });
            }
            (Some(Quote::Wrote(_)), None) if kind == GapKind::MissingAffordance && words(&gap["words"]).is_some_and(|text| unreceipted(&text)) => outcome.omitted.push(format!("a reach in a line said with no receipt that it went out: {}", gap["words"])),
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
    for (_, posted) in receipts.iter().enumerate().filter(|(at, _)| !unbacked.contains(at)) {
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
    // Each draft of hers that did not go out and that no row above tells, said plainly (map 16.35.6): derived from the
    // drafts and what became of each, never from a label. A draft said, added to a line, left for Self or refused is told by
    // its own row or receipt; one an addressee or elsewhere gap names is told by the gap; words a receipt shows went out
    // went out.
    for draft in decision["drafts"].as_array().into_iter().flatten() {
        let n = &draft["n"];
        let Some(text) = words(&draft["text"]) else { continue };
        let names = |key: &str, field: &dyn Fn(&Value) -> &Value| decision[key].as_array().into_iter().flatten().any(|item| field(item) == n);
        let acted = names("said", &|line| &line["rests_on"]["draft"]) || names("amended", &|item| &item["draft"]) || names("suggestions", &|item| &item["draft"]) || names("refused", &|item| &item["draft"]);
        let gapped = decision["gaps"].as_array().into_iter().flatten().any(|gap| gap["from"] == "draft" && gap["draft"] == *n && matches!(serde_json::from_value::<GapKind>(gap["kind"].clone()), Ok(GapKind::Addressee | GapKind::Elsewhere)));
        if acted || gapped {
            continue;
        }
        rows.push((n, outcome.parts.len()));
        outcome.parts.push(Part::Unsent { room: room.clone(), text: Words::new(text), reach: false });
    }
    // One draft, one row (K63): a reach naming a draft some row tells is a clause of that row; one whose draft no row tells is
    // its own row.
    for (draft, quote) in reaching {
        match rows.iter().find(|(told, _)| **told == *draft) {
            Some((_, at)) => outcome.parts[*at].add_reach(),
            None => outcome.parts.push(Part::Gap { kind: GapKind::MissingAffordance, room: room.clone(), quote, reach: false }),
        }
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
/// `edited` receipt has no refusal, means her words reached it, so the row would be false: it is omitted and reported.
/// Rows that are receipts (`Said`, `SaidUnbacked`, `Amended`) are untouched.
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
        outcome.omitted.push(format!("a {} of words a receipt shows reached {room}: {text}", part.row()));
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
            Self::Refused { reach, .. } | Self::Gap { reach, .. } | Self::NotAmended { reach, .. } | Self::Unsent { reach, .. } => *reach,
            _ => false,
        }
    }

    /// Tells this draft's row that a reach she cannot do names it (K63).
    fn add_reach(&mut self) {
        if let Self::Refused { reach, .. } | Self::Gap { reach, .. } | Self::NotAmended { reach, .. } | Self::Unsent { reach, .. } = self {
            *reach = true;
        }
    }

    /// The words of hers this row says did not reach its room, and that room (K49): what `settle` checks against the
    /// receipts. None for a row that is a receipt, or that carries no words of hers.
    fn own_words(&self) -> Option<(Option<&str>, &Words)> {
        match self {
            Self::Refused { room, text, .. } | Self::Unfinished { room, text, .. } | Self::Unsent { room, text, .. } => Some((room.as_deref(), text)),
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
            Self::Unsent { .. } => "draft that did not go out",
            Self::Unknown { .. } => "line that may not have gone out",
            Self::NotAmended { .. } => "unmade addition",
            _ => "row",
        }
    }

    /// Where the part falls in what she is told (16.20.5): what broke, then what did not happen, then what her body cannot do, then what
    /// reached the room, then a later step that broke.
    fn rank(&self) -> u8 {
        match self {
            Self::Failed => 0,
            Self::SetAside { .. } | Self::NotKept => 1,
            Self::Refused { .. } | Self::Gap { .. } | Self::Unfinished { .. } | Self::Unsent { .. } | Self::Unknown { .. } | Self::NotAmended { .. } | Self::NoteRefused(_) | Self::ReadFailed { .. } | Self::ReadRefused { .. } => 1,
            Self::SaidUnbacked { .. } | Self::Amended { unbacked: true, .. } => 2,
            Self::Said { .. } | Self::Amended { .. } | Self::NoteLeft(_) | Self::Read { .. } => 3,
            Self::BrokeAfter { .. } => 4,
        }
    }

    /// What reached the room, from the part's receipt alone (16.20.5, I16.10): "{Room} has …" only where a receipt says a
    /// line went out or was added to, a note only where the record holds it, and otherwise what reached no one. No other
    /// clause of a line says what reached the room. Each slot of words is the form's (K46): her words verbatim (`Told`), or
    /// None and the row's sentence without them (`Event`). Each row writes both, so no sentence has a second author (map
    /// 16.29.10).
    fn reached(&self, her: Forms, form: Form) -> String {
        let Forms { subj, cap_subj, obj, poss, .. } = her;
        let place = |room: &Option<String>| room.clone().unwrap_or_else(|| "the room".to_owned());
        match self {
            Self::Said { room, text } | Self::SaidUnbacked { room, text } => match form.words(text) {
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
            Self::Refused { room, .. } | Self::Unfinished { room, .. } => format!("Nothing of this reached {}:", place(room)),
            // A draft that did not go out, said plainly (map 16.35.6): code's fact, with no reason of anyone's.
            Self::Unsent { text, .. } => match form.words(text) {
                Some(quote) => format!("{cap_subj} had drafted {quote}, and it did not go out."),
                None => format!("{cap_subj} had drafted a line, and it did not go out."),
            },
            Self::Unknown { room, text } => match form.words(text) {
                Some(quote) => format!("{cap_subj} said {quote} in {}, and it may or may not have gone out.", place(room)),
                None => format!("{cap_subj} said a line in {}, and it may or may not have gone out.", place(room)),
            },
            Self::Gap { kind: GapKind::Addressee | GapKind::Elsewhere, .. } => "Nothing reached anyone.".to_owned(),
            Self::Gap { kind: GapKind::MissingAffordance, .. } => "Nothing happened.".to_owned(),
            Self::NotAmended { refusal: None, room, .. } => format!("Nothing changed, and nothing reached {}:", place(room)),
            Self::NotAmended { refusal: Some(_), room, .. } => format!("Nothing changed in {}:", place(room)),
            Self::NoteRefused(Refusal::SecondNote) => "No second note was left:".to_owned(),
            Self::NoteRefused(_) => "No note was left:".to_owned(),
            Self::Failed => format!("Nothing reached the room, and nothing {subj} meant last time happened:"),
            Self::NotKept => format!("What {subj} meant to keep from that turn was not kept."),
            Self::SetAside { room, .. } => format!("Nothing reached {}.", place(room)),
            Self::BrokeAfter { room } => format!("Nothing more reached {}:", place(room)),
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
            Self::Unsent { .. } => reach.clone(),
            Self::Unknown { .. } => String::new(),
            Self::Amended { unbacked: false, .. } => " The rest of the line is as it was.".to_owned(),
            Self::Amended { unbacked: true, .. } => format!(" The rest of the line is as it was. What {subj} added promises something {subj} {has} no way to do, now or later, and it will not happen by itself."),
            Self::SaidUnbacked { .. } => format!(" It promises something {subj} {has} no way to do, now or later, and it will not happen by itself. The line stands as {subj} wrote it; {subj} can add to it."),
            Self::NoteLeft(_) => format!(" It waits in Self's inbox until Self reads it; nothing tells {obj} when, and nothing in it happens by itself."),
            Self::Refused { reason: Refusal::Echo, .. } => format!(" What {subj} wrote was mostly the words {subj} had just been sent, so none of it was sent.{reach}"),
            Self::Refused { reason: Refusal::NoRoom, text, .. } => format!(" That turn had no room for {obj} to speak in, so it was not sent.{}", drafted(text)),
            Self::Refused { reason: Refusal::NotQuotable, text, .. } => format!(" the line {subj} meant to reply to is not one {subj} can reply to here.{}", drafted(text)),
            // Code's own reason, as the report says it (map 16.29.8): her words did not reach where she meant them.
            Self::Refused { reason: Refusal::SecondAmend, text, .. } => format!(" {}.{}", Refusal::SecondAmend.why(), drafted(text)),
            Self::Refused { text, .. } => format!(" {subj} had already sent {} that turn.{}", lines_word(), drafted(text)),
            Self::Gap { kind: GapKind::Addressee, quote, .. } => after(format!("{cap_subj} meant to send this and it was unclear to whom"), quote),
            Self::Gap { kind: GapKind::Elsewhere, quote, .. } => after(format!("{cap_subj} meant this for another room or another time, and nothing carries it there; it arrives only if {subj} send{s} it there"), quote),
            // A draft she had drafted ends the row (K63); a passage of her thought stands beside the reach.
            Self::Gap { kind: GapKind::MissingAffordance, quote: quote @ Quote::Wrote(_), .. } => format!(" {cap_subj} reached for something {subj} {has} no way to do from here, now or later, and it will not happen by itself. That {subj} wanted it is kept in {poss} record; no one has taken it up.{}", shown(quote)),
            Self::Gap { kind: GapKind::MissingAffordance, quote, .. } => format!(" {cap_subj} reached for something {subj} {has} no way to do from here, now or later, and it will not happen by itself.{} That {subj} wanted it is kept in {poss} record; no one has taken it up.", shown(quote)),
            Self::Gap { quote, .. } => format!(" {cap_subj} meant to say something and wrote no words to send.{}", shown(quote)),
            Self::Unfinished { text, by_limit: false, .. } => format!(" the turn ended before {subj} finished writing it.{}", drafted(text)),
            Self::Unfinished { text, by_limit: true, .. } => format!(" the length limit cut it before {subj} finished writing it.{}", drafted(text)),
            Self::NotAmended { refusal: None, added, .. } => format!(" the line {subj} meant to add to is not one {subj} can add to here.{}", drafted(added)),
            Self::NotAmended { refusal: Some(refusal), added, .. } => {
                let why = match refusal {
                    EditRefusal::NotFound => "the line is gone.".to_owned(),
                    EditRefusal::NotHers => format!("the line is not {poss}."),
                    EditRefusal::TooLong => "the line would be too long.".to_owned(),
                    EditRefusal::NoEditAtTheMouth => "a line cannot be added to once it is said here.".to_owned(),
                };
                format!(" {why}{}", drafted(added))
            }
            Self::NoteRefused(Refusal::SecondNote) => " one a turn.".to_owned(),
            Self::NoteRefused(_) => format!(" it carried something {subj} may not pass on."),
            Self::Failed => format!(" the turn broke off, not by {poss} choice."),
            Self::NotKept => String::new(),
            Self::SetAside { line, .. } => match line.as_ref().and_then(|(sender, text)| form.name(sender).zip(form.words(text))) {
                Some((sender, quote)) => format!(" {} turn on {sender}'s line {quote} failed twice, so it was set aside.", capitalized(poss)),
                None => format!(" {} turn on a line there failed twice, so it was set aside.", capitalized(poss)),
            },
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
