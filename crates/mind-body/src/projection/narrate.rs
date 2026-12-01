//! The Projector's narration, the Persona stage's turn, and the judge that measures them: one tool-less
//! connector call each; and `KitModel::step`, the one call that hands back tool calls (the agent's, `agent`).
//!
//! `KitModel` is the stream organ's `KitProjector`, copied here when the stream was parked
//! (`persona-only-divergence-parked`), so the Projector has one caller on the connector.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use chrono::Utc;
use ghostlight_persona_projection::{PersonaPrompt, build_persona_prompt};
use model_connector::{CacheRetention, ConnectorClient, ConnectorClientError, FailureKind, InputItem, ProviderRequest, ReasoningEffort, Refusal, StopReason, ToolDefinition, TransportDisposition, TransportEventPayload, TransportInvocation, TransportOutcome};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::select::{Forms, Packet, TurnKind, capitalized, named_pronouns, voiced};
use super::tuning::Tuning;

/// One tool-less model turn. `KitModel` is the one live owner; a test answers with recorded text.
pub trait Model {
    /// One turn of `model`: `prompt` is its one user text and `request_id` its identity on the connector. With a
    /// `schema` (a JSON Schema object) it is a schema turn, and the answer is the structured-output object alone. A
    /// failed turn keeps whatever usage the connector reported for it.
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed>;

}

/// A turn that produced no answer: why, and what it cost when the connector's receipt says (a refusal, a fault before
/// the provider, or a failure with no usage block costs none). A receipt whose usage block is missing or malformed does
/// not decode at all: that is model-connector's error, reported as the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub reason: String,
    /// No answer could be had, by the connector's typed kind (`client_outage`, `refusal_outage`, `failure_outage`): not that the
    /// request or the answer was bad. A turn that fails this way is retried on every start and charges no line a strike; every
    /// other failure, set wherever it is made or not at all, is a strike.
    pub outage: bool,
    pub usage: Option<Spent>,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

/// The failures that are outages, by the connector's own typed kinds, each match naming every variant so a kind the connector adds
/// is a compile error here, not a silent default. The deterministic ones (the request or its answer is what the connector
/// refused, or its own frame bound) are strikes against the line, as is every failure that names no kind.
pub(crate) fn client_outage(fault: &ConnectorClientError) -> bool {
    match fault {
        ConnectorClientError::Connection(_) | ConnectorClientError::Transport(_) => true,
        ConnectorClientError::InvalidConfig | ConnectorClientError::FrameSize | ConnectorClientError::RequestIdTooLong => false,
    }
}

pub(crate) fn refusal_outage(refusal: &Refusal) -> bool {
    match refusal {
        Refusal::Expired | Refusal::Capacity | Refusal::InFlight | Refusal::Indeterminate | Refusal::ProviderRejected => true,
        Refusal::IdentitySubstitution | Refusal::ProviderDigestSubstitution | Refusal::ModelNotAllowed | Refusal::OutputBound | Refusal::PayloadBound | Refusal::ReplayConflict | Refusal::Malformed | Refusal::ForeignReasoningState => false,
    }
}

pub(crate) fn failure_outage(kind: &FailureKind) -> bool {
    match kind {
        FailureKind::RateLimited | FailureKind::Unavailable | FailureKind::Timeout | FailureKind::Authentication => true,
        FailureKind::ResultSize | FailureKind::InvalidRequest | FailureKind::Provider => false,
    }
}

impl Failed {
    fn without_usage(reason: impl Into<String>) -> Self {
        Self { reason: reason.into(), outage: false, usage: None }
    }
}

fn spent(model: &str, usage: &model_connector::Usage) -> Spent {
    Spent { model: model.to_owned(), input_tokens: usage.input_tokens, output_tokens: usage.output_tokens, cache_read_tokens: usage.cache_read_tokens, cache_write_tokens: usage.cache_write_tokens, reasoning_tokens: usage.reasoning_tokens }
}

/// A model's answer, and what the turn cost as the connector counted it: none when the answerer counts nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub usage: Option<Spent>,
}

/// One turn's tokens, by the model that ran it, as the connector's receipt reports them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: Option<u64>,
}

/// What the connector's request asks of the model beside the user text. It names no frame: each stage's prompt carries its own.
pub(crate) const INSTRUCTIONS: &str = "Write only the text the request asks for.";
/// A runaway guard for every stage's call, thinking included (K66, map 16.34.4), never a budget: the Projector and the
/// Persona are bounded by their word budgets, and the Interpreter's answer, which has none, grows with the drafts, the
/// lines listed and the judgments its contract requires (R17: p99 860, max 991 under a cap of 1024, which cut X.5 r2's
/// call four times over). Output is paid as produced, so a normal call costs the same; a runaway costs up to this, and
/// the claude connector's own output-limit recovery may ask up to three times more before it fails.
pub(crate) const MAX_OUTPUT_TOKENS: u32 = 4096;
const CONNECTOR_FRAME_BYTES: usize = 256 * 1024;
const INVOCATION_LIFE_MS: u64 = 60_000;

/// The connector key: the credential file `connector-key` in systemd's credentials directory, read once and trimmed. Its
/// error names the credential and never a byte of the file.
pub fn connector_key(credentials: &Path) -> Result<String> {
    let key = std::fs::read_to_string(credentials.join("connector-key")).map_err(|_| anyhow!("the connector-key credential could not be read"))?;
    Ok(key.trim().to_owned())
}

/// One connector call by `caller` (her instance). Loopback only, as the kit is. Each call is its own request: the
/// conversation it carries is the caller's, and nothing is held here between calls. `ask` is its tool-less turn; `step`
/// is the one call that hands back tool calls, the agent's (`agent`).
pub struct KitModel {
    client: ConnectorClient,
    caller: String,
}

/// One tool call the model asked for, as the connector's transcript names it. `arguments` is the model's JSON text,
/// unread here: the executor that owns the tool parses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

/// One request of `KitModel::step`. `input` is the whole conversation, ending on user text or on a tool result; `tools`
/// may be empty, which makes the turn tool-less. `retention` asks the provider to cache the input's prefix.
pub struct StepRequest<'a> {
    pub request_id: &'a str,
    pub conversation_id: &'a str,
    pub model: &'a str,
    pub instructions: &'a str,
    pub tools: &'a [ToolDefinition],
    pub input: Vec<InputItem>,
    pub retention: Option<CacheRetention>,
    /// A JSON Schema object: a schema turn, answered with the structured output alone.
    pub schema: Option<&'a str>,
}

/// What one call handed back: the items it adds to the conversation, verbatim and in order (text, tool calls and the
/// reasoning states, replayed as they came), the text and the tool calls on their own, why it stopped, and what it cost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stepped {
    pub items: Vec<InputItem>,
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub stop: StopReason,
    pub usage: Spent,
}

impl KitModel {
    /// `endpoint` is the kit's loopback address; `connection_key` is the caller's key, read by the binary and never printed.
    pub fn open(endpoint: SocketAddr, connection_key: String, caller: &str, timeout: Duration) -> Result<Self> {
        if !endpoint.ip().is_loopback() {
            bail!("the connector endpoint is not a loopback address");
        }
        let client = ConnectorClient::new(endpoint, connection_key, CONNECTOR_FRAME_BYTES, Some(timeout)).map_err(|_| anyhow!("the connector client could not be configured"))?;
        Ok(Self { client, caller: caller.to_owned() })
    }
}

impl KitModel {
    /// One connector call, whatever the model stopped on: a stop other than `EndTurn` is an answer here, with its `stop`,
    /// for the caller to read. Tool choice is `auto`: `required` is refused on the models she runs. A refusal, a fault
    /// before the provider and a provider failure are `Failed`, with the usage the connector reported.
    pub fn step(&self, request: StepRequest<'_>) -> std::result::Result<Stepped, Failed> {
        let model = request.model;
        let native: Vec<u8> = request
            .input
            .iter()
            .flat_map(|item| match item {
                InputItem::UserText { text } | InputItem::AssistantText { text } => text.as_bytes().to_vec(),
                InputItem::ToolCall { arguments, .. } => arguments.as_bytes().to_vec(),
                InputItem::ToolResult { output, .. } => output.as_bytes().to_vec(),
                InputItem::ReasoningState { .. } => Vec::new(),
            })
            .collect();
        let mut provider = ProviderRequest::new(request.request_id, request.conversation_id, model, request.instructions, MAX_OUTPUT_TOKENS);
        provider.input = request.input;
        provider.tools = request.tools.to_vec();
        provider.cache_retention = request.retention;
        // The claude connector passes it as `--json-schema` and returns the structured output alone; a schema turn
        // hands out no resume handle, which no schema stage here needs.
        provider.output_schema_json = request.schema.map(str::to_owned);
        provider.reasoning_effort = Some(ReasoningEffort::Low);
        let expires = u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default() + INVOCATION_LIFE_MS;
        let invocation = TransportInvocation::new(&self.caller, expires, Sha256::digest(&native).into(), provider).map_err(|_| Failed::without_usage("the request is not a valid connector request"))?;
        let result = self.client.execute(&invocation).map_err(|fault| Failed { reason: format!("the connector did not answer: {fault}"), outage: client_outage(&fault), usage: None })?;
        match &result.disposition {
            TransportDisposition::Refused(reason) => Err(Failed { reason: format!("the connector refused the call: {reason:?}"), outage: refusal_outage(reason), usage: None }),
            TransportDisposition::Transported { events, receipt } => match &receipt.outcome {
                TransportOutcome::Completed { stop_reason, usage, .. } => {
                    let (mut text, mut calls) = (String::new(), Vec::new());
                    for event in events {
                        match &event.payload {
                            TransportEventPayload::TextDelta { text: delta } => text.push_str(delta),
                            TransportEventPayload::ToolCall { call_id, name, arguments } => calls.push(ToolCall { call_id: call_id.clone(), name: name.clone(), arguments: arguments.clone() }),
                            TransportEventPayload::ReasoningState { .. } => {}
                        }
                    }
                    Ok(Stepped { items: result.transcript_items(), text, calls, stop: *stop_reason, usage: spent(model, usage) })
                }
                TransportOutcome::Failed { kind, usage, .. } => Err(Failed { reason: format!("the provider failed the call: {kind:?}"), outage: failure_outage(kind), usage: usage.as_ref().map(|usage| spent(model, usage)) }),
            },
        }
    }

    /// A tool-less turn that must end: `step` with no tools, and any other stop is a failure that keeps its usage.
    fn run(&self, request_id: &str, model: &str, input: Vec<InputItem>, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        let stepped = self.step(StepRequest { request_id, conversation_id: request_id, model, instructions: INSTRUCTIONS, tools: &[], input, retention: None, schema })?;
        if stepped.stop != StopReason::EndTurn || !stepped.calls.is_empty() {
            return Err(Failed { reason: format!("the model's turn ended early: {:?}", stepped.stop), outage: false, usage: Some(stepped.usage) });
        }
        Ok(Answer { text: stepped.text, usage: Some(stepped.usage) })
    }
}

/// One model shared by several holders: the drain's stages and her agent call the same connection.
impl<T: Model + ?Sized> Model for std::rc::Rc<T> {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        (**self).ask(request_id, model, prompt, schema)
    }
}

impl Model for KitModel {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        self.run(request_id, model, vec![InputItem::UserText { text: prompt.to_owned() }], schema)
    }

}

// ---------------------------------------------------------------------------------------------
// Narration.

pub(crate) fn word_budget(kind: TurnKind, tuning: &Tuning) -> usize {
    if kind == TurnKind::Beat { tuning.projector.beat_words } else { tuning.projector.words }
}

/// The Projector's frame: Huginn's, not Ghostlight's (map section 16.3). Ghostlight's projector membrane forbids any
/// interior its world kernel did not assert; a Mind's interior is the point of her stream. Kept from it: render only what
/// the context and stimulus establish, an absence is unavailable and suspicion is uncertainty, no recap, never choose
/// actions, emit schemas, expose field names or claim world effects, and the word budget. Its "say plainly what is
/// unknown" is deleted (map 16.21): beside an arrival it made the stream name what she does not hold; the no-furnishing
/// sentence keeps the absence unfilled. Nothing in it tells her what she has not yet read (map 16.20.1). Dropped: its ban on temperament, mood and inner voice, "no metaphor, no atmosphere",
/// "say only what changes the decision" and "a thin moment gets a thin stream". Added: the first person and the present
/// tense; what the packet's headings mean (map 16.5, I16.4); that what came of her last turn is news she is only now
/// finding out, rendered as noticed and never as a list (map 16.16); that the notes are material,
/// never wording, and how her words run (under its own heading, map 16.19.3) is idiom, never material; that her body is how the
/// moment is perceived, not news, and a lack in it is felt only when the moment reaches for it (map 16.6); no invented act, event or
/// line of hers or anyone's; focus on two or three notes (map 16.8: the frame owns focus, the byte caps are guards); and
/// no options and no steering toward a decision. A fix to Ghostlight's membrane is read and ported here on purpose;
/// nothing reaches this frame from it. In her own pronouns (map 16.19.7): never a generic "they" beside a packet in "he".
pub(crate) fn projector_frame(her: Forms) -> String {
    let Forms { subj, obj, poss, be, s, .. } = her;
    let cap_poss = capitalized(poss);
    format!(
        "{PROJECTOR_OPENING} Write one person's present moment from inside it, in the first person and the present tense: the lived stream {subj} will go on to continue in {poss} own thought. {cap_poss} interior is the point: what {subj} feel{s}, want{s}, fear{s} and remember{s}, and how the people here sit with {obj}, rendered as lived, not listed.

Render only what is established below: who {subj} {be} and {poss} present under its headings. Anything absent from these is unavailable: render suspicion or speculation as uncertainty, never as remembered or perceived fact. Furnish no place, object or event these do not give: no act or event of {poss} own (nothing {subj} did, drafted, sent or decided) and no line anyone said that is not below. Each heading says what its lines are. What came of {poss} last turn is what came of what {subj} last meant to do, which {subj} {be} only now finding out: whenever something {subj} meant did not happen, the stream begins from it, as {subj} notice{s} it, never as a list; when all of it happened, it may pass in a clause or not at all. Here and now is the hour, how {poss} mood leans when it does, and the room as it stands. {cap_poss} body is how the moment reaches {obj} and how {subj} can answer it: it is not news to {obj}, and a lack in it is felt only when the moment reaches for something it cannot do. The people here are as {subj} hold{s} them, not as those people are. The notes about {obj} were set down at another time, by others and by {poss} own past self: all of it is material for the stream and never its wording. How {poss} words run is the stream's idiom, never its material: it shows in how the stream moves, and nothing in the stream remarks on it.

Render the two or three notes this moment touches and leave the rest, but what presses on {obj} and what {subj} mean{s} to do, the feelings in {poss} mood and {poss} standing tendencies are with {obj} whether or not the moment touches them: let them color the stream without naming them as a list. Do not recap the notes. Do not weigh options, list what {subj} might say or do, or steer toward a decision: end where the moment is, not on a resolution. Do not choose actions, emit schemas, expose field names or ids, or claim world effects."
    )
}

/// How every Projector prompt begins, whoever she is: the test doubles route on it.
pub(crate) const PROJECTOR_OPENING: &str = "You are a private Projector.";

/// The Projector's prompt, in this order: the frame, how her words run (her voice, under its own heading, map 16.19.3),
/// the tuning's guidance, the lens as where to begin, her name, the packet's headed sections, what reaches her on a turn
/// no one spoke to her (none on a chat turn, map 16.20.1), and the word budget. So a chat turn's prompt ends on her
/// material, never on the person waiting.
pub(crate) fn projector_prompt(packet: &Packet, tuning: &Tuning) -> String {
    let her = packet.forms;
    let voice = if packet.voice.is_empty() { String::new() } else { format!("How {} words run:\n{}\n\n", her.poss, packet.voice) };
    let who = if packet.tendencies.is_empty() { packet.name.clone() } else { format!("{}
{}", packet.name, packet.tendencies) };
    let arrival = if packet.arrival.is_empty() { String::new() } else { format!("\n\nWhat reaches {}:\n{}", her.obj, packet.arrival) };
    format!(
        "{}\n\n{voice}Guidance:\n{}\n\nBegin from {}.\n\nWho {} {}:\n{}\n\n{}{arrival}\n\nUse at most {} words. Return only the lived stream.",
        projector_frame(her),
        voiced(tuning.projector.guidance.trim(), her),
        packet.lens.words(&packet.forms),
        her.subj,
        her.be,
        who,
        packet.context,
        word_budget(packet.kind, tuning),
    )
}

/// A character that is a word on its own: Han, kana and Hangul are written without spaces, so each counts as one.
fn cjk(c: char) -> bool {
    matches!(u32::from(c), 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0x20000..=0x2FFFF)
}

/// CJK and full-width punctuation (`。`, `，`, `！`, `？`, `「」`): it belongs to the word before it and starts none.
fn cjk_punctuation(c: char) -> bool {
    matches!(u32::from(c), 0x3000..=0x303F | 0xFF01..=0xFF0F | 0xFF1A..=0xFF20 | 0xFF3B..=0xFF40 | 0xFF5B..=0xFF65)
}

/// The byte offset where each word of `text` begins: a run of non-space characters is one word, and a CJK character is
/// a word of its own.
fn word_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut in_word = false;
    for (at, c) in text.char_indices() {
        if c.is_whitespace() || cjk_punctuation(c) {
            in_word = false;
        } else if cjk(c) {
            starts.push(at);
            in_word = false;
        } else if !in_word {
            starts.push(at);
            in_word = true;
        }
    }
    starts
}

/// The share of the budget a sentence cut must keep; below it the word cut keeps more of the stream.
const SENTENCE_CUT_FLOOR: f64 = 0.6;

// ---------------------------------------------------------------------------------------------
// The Persona stage.

/// What the Persona is shown as her moment: the Projector's narration, then what was said to her and in her room,
/// verbatim, as code rendered it (map section 3.2: the Projector never paraphrases what she heard).
pub(crate) fn lived_stream(narration: &str, heard: &str) -> String {
    if heard.trim().is_empty() { narration.to_owned() } else { format!("{narration}\n\n{heard}") }
}

/// What the Persona reads after the stream: her view (what came of her last turn, her side of the conversation, her
/// domain), then the room. When someone turned to
/// her, the stream ends on that arrival, so the room opens
/// on it: the bridged lines (`Packet::bridged`), then the conversation's speech cues (`The room: …`, map 16.20.2) last,
/// where she drafts or stays silent knowing who is waiting. Otherwise the cues first, then what was said, verbatim.
pub(crate) fn read_after(packet: &Packet) -> String {
    let room = room_after(packet);
    // What is in front of her besides the room, first (map 16.23.1); the room, then what the other waking rooms said, last.
    [packet.in_view.as_str(), room.as_str(), packet.elsewhere.as_str()].into_iter().filter(|part| !part.trim().is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// The room as she reads it after the stream (`read_after`).
fn room_after(packet: &Packet) -> String {
    if !packet.bridged.is_empty() {
        return if packet.speaking.is_empty() { packet.bridged.clone() } else { format!("{}\n\nThe room: {}", packet.bridged, packet.speaking) };
    }
    match (packet.speaking.is_empty(), packet.heard.trim().is_empty()) {
        (true, _) => packet.heard.clone(),
        (false, true) => format!("The room: {}", packet.speaking),
        (false, false) => format!("The room: {}\n{}", packet.speaking, packet.heard),
    }
}

/// The Persona stage's prompt: Ghostlight's prose-only membrane over her name and her lived stream; her voice reaches her
/// only as the Projector rendered it (map 16.4). No field name, number, schema or instruction of hers reaches it
/// (invariant 7). The domain guidance is the tuning's setting line alone: she is asked for her inner voice and for no speech, and
/// Ghostlight's membrane is unchanged.
pub(crate) fn persona_prompt(packet: &Packet, narration: &str, tuning: &Tuning) -> String {
    let domain_guidance = voiced(tuning.persona.guidance.trim(), packet.forms);
    let after = read_after(packet);
    // The pronouns of anyone named in what she reads, in view or not (Soul's R6).
    let named = named_pronouns(&format!("{narration}\n{after}"), tuning, &packet.own_sender);
    let domain_guidance = if named.is_empty() { domain_guidance } else { format!("{domain_guidance}\n\nPronouns of the people named here: {}.", named.join("; ")) };
    build_persona_prompt(&PersonaPrompt { identity: &packet.name, lived_stream: &lived_stream(narration, &after), domain_guidance: &domain_guidance, word_budget: tuning.persona.words })
}

/// The share of the narration's word trigrams that also appear in what she heard: a lexical overlap, cheap and blind to
/// paraphrase, over `span::tokens`, so typographic punctuation reads as the locator reads it (K52). A metric in the
/// narration reports: 0 is no shared word run.
pub(crate) fn heard_overlap(narration: &str, heard: &str) -> f64 {
    let trigrams = |text: &str| -> Vec<(String, String, String)> {
        let words: Vec<String> = super::span::tokens(text).collect();
        words.windows(3).map(|three| (three[0].clone(), three[1].clone(), three[2].clone())).collect()
    };
    let told = trigrams(narration);
    if told.is_empty() {
        return 0.0;
    }
    let heard: BTreeSet<(String, String, String)> = trigrams(heard).into_iter().collect();
    told.iter().filter(|three| heard.contains(three)).count() as f64 / told.len() as f64
}

/// Whether a narration lays out options for her: "I may…", "I could…", "she might…", "nothing asks me to…". The Projector
/// renders the moment and the Persona decides; a menu of choices is the Projector deciding. A lexical flag on a narrow
/// form, reported as a metric, never a filter.
pub(crate) fn offers_options(narration: &str) -> bool {
    let lower = format!(" {} ", super::span::fold_text(narration).to_lowercase());
    ["i may ", "i could ", "i might ", "she may ", "she could ", "she might ", "nothing asks me", "nothing asks her", "or i could", "or she could"]
        .iter()
        .any(|form| lower.contains(&format!(" {form}")) || lower.contains(&format!(". {form}")) || lower.contains(&format!(", {form}")))
}

/// `text` held to `max` words (whitespace-separated, each CJK character one); the model's count is not trusted. An
/// overrun is cut at the last sentence end inside the budget, so the stream ends on a whole sentence, when that keeps
/// at least 60% of the budget; otherwise, or with no sentence end inside it, it is cut after the `max`-th word. No
/// abbreviation list: a cut after "e.g." is accepted.
pub(crate) fn cap_words(text: &str, max: usize) -> String {
    let text = text.trim();
    let starts = word_starts(text);
    let Some(&over) = starts.get(max) else { return text.to_owned() };
    let within = text[..over].trim_end();
    match last_sentence_end(within) {
        Some(end) if words(&within[..end]) as f64 >= SENTENCE_CUT_FLOOR * max as f64 => within[..end].to_owned(),
        _ => within.to_owned(),
    }
}

/// The byte just past the last sentence end in `text`: a `.`, `!`, `?` or `…` with any closing quotes or brackets after
/// it, followed by whitespace or the end of the text; or a `。`, `！` or `？`, which ends a sentence where it stands.
fn last_sentence_end(text: &str) -> Option<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut found = None;
    for (index, (at, c)) in chars.iter().enumerate() {
        let full_width = matches!(c, '。' | '！' | '？');
        if !full_width && !matches!(c, '.' | '!' | '?' | '…') {
            continue;
        }
        let mut end = at + c.len_utf8();
        let mut next = index + 1;
        while let Some((close_at, close)) = chars.get(next).filter(|(_, close)| matches!(close, '"' | '\'' | '”' | '’' | ')' | ']' | '」' | '』')) {
            end = close_at + close.len_utf8();
            next += 1;
        }
        if full_width || chars.get(next).is_none_or(|(_, after)| after.is_whitespace()) {
            found = Some(end);
        }
    }
    found
}

/// Words as the cap counts them.
pub(crate) fn words(text: &str) -> usize {
    word_starts(text).len()
}

/// The one kebab form that is ordinary English: "short-term" folds to the schema key `shortTerm`, and prose must not fail
/// the judge for it. `shortTerm`, `short_term` and the run-together `shortterm` are still caught.
const KEBAB_ENGLISH: &str = "short-term";

/// Her persona state's schema: its property names are the identifiers a narration must never carry.
const PERSONA_SCHEMA: &str = include_str!("../../../../schemas/cultnet/gamecult.persona_state.v0.schema.json");

/// An identifier as compared: lowercased with its underscores and hyphens gone, so `socialBonds`, `SocialBonds`,
/// `social_bonds`, `social-bonds`, `SOCIAL_BONDS` and `socialbonds` are one.
fn folded(identifier: &str) -> String {
    identifier.chars().filter(|c| !matches!(c, '_' | '-')).flat_map(char::to_lowercase).collect()
}

/// Whether a word is shaped like an identifier rather than prose: an underscore, or a capital after its first letter.
fn identifier_shaped(word: &str) -> bool {
    word.contains('_') || word.chars().skip(1).any(char::is_uppercase)
}

fn keys_of(value: &serde_json::Value, schema: bool, into: &mut BTreeSet<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, inner) in map {
                if schema && key == "properties"
                    && let Some(properties) = inner.as_object()
                {
                    into.extend(properties.keys().cloned());
                }
                if !schema {
                    into.insert(key.clone());
                }
                keys_of(inner, schema, into);
            }
        }
        serde_json::Value::Array(values) => values.iter().for_each(|inner| keys_of(inner, schema, into)),
        _ => {}
    }
}

/// The folded compound identifiers of the persona schema and of the tuning: a plain word such as `trust` or
/// `tension` is prose and is not among them.
fn identifiers() -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    if let Ok(schema) = serde_json::from_str::<serde_json::Value>(PERSONA_SCHEMA) {
        keys_of(&schema, true, &mut keys);
    }
    if let Ok(tuning) = serde_json::to_value(Tuning::default()) {
        keys_of(&tuning, false, &mut keys);
    }
    keys.into_iter().filter(|key| identifier_shaped(key)).map(|key| folded(&key)).collect()
}

/// The identifiers of typed state a narration carries: any token that folds to a compound property name of her persona
/// schema or a tuning key, in every case convention (camelCase, PascalCase, snake_case, SCREAMING_CASE, kebab-case and
/// run together), and any id the packet named (`ids`), as an exact token when it cannot be a plain word, or inside
/// brackets as the packet writes it. Only compound names are known, so a plain word such as `trust`, `tension` or
/// `values` is prose: "need-to-know", "trust:" and "Tension:" pass. A small deterministic guard on identifiers, never on
/// meaning.
pub(crate) fn field_names(narration: &str, ids: &[String]) -> Vec<String> {
    let known = identifiers();
    let mut found = BTreeSet::new();
    for token in narration.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).map(|token| token.trim_matches('-')).filter(|token| !token.is_empty()) {
        if known.contains(&folded(token)) && !token.eq_ignore_ascii_case(KEBAB_ENGLISH) {
            found.insert(token.to_owned());
        }
    }
    let tokens: BTreeSet<&str> = narration.split_whitespace().map(|token| token.trim_matches(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == ':'))).collect();
    for id in ids {
        let compound = id.contains(['-', '_', ':']) || id.chars().any(|c| c.is_ascii_digit());
        if (compound && tokens.contains(id.as_str())) || narration.contains(&format!("[{id}]")) {
            found.insert(id.clone());
        }
    }
    found.into_iter().collect()
}

// ---------------------------------------------------------------------------------------------
// The eval: distinct-2 and the judge.

/// Distinct bigrams over all bigrams of the narrations, lowercased words: 1 is no repetition.
pub(crate) fn distinct_2(narrations: &[String]) -> f64 {
    let mut all = 0usize;
    let mut distinct = BTreeSet::new();
    for narration in narrations {
        let words: Vec<String> = narration.split_whitespace().map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).filter(|word| !word.is_empty()).collect();
        for pair in words.windows(2) {
            all += 1;
            distinct.insert((pair[0].clone(), pair[1].clone()));
        }
    }
    if all == 0 { 0.0 } else { distinct.len() as f64 / all as f64 }
}

/// The judge's question: which of two packets a narration was written from.
pub(crate) fn judge_prompt(first: &Packet, second: &Packet, narration: &str) -> String {
    let poss = first.forms.poss;
    format!(
        "Two descriptions, A and B, of one person's present moment differ in what is on {poss} mind. Below them is a first-person passage written from exactly one of them. Answer with the single letter of the description the passage was written from: A or B.\n\nA:\n{}\n{}\n\nB:\n{}\n{}\n\nPassage:\n{narration}\n\nAnswer A or B.",
        first.context, first.arrival, second.context, second.arrival
    )
}

/// The judge's letter, or None when its answer does not start with one.
pub(crate) fn judged(answer: &str) -> Option<char> {
    answer.trim().trim_start_matches(['*', '"', '\'', '(']).chars().next().map(|c| c.to_ascii_uppercase()).filter(|c| *c == 'A' || *c == 'B')
}
