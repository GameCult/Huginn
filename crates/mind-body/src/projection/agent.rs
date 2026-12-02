//! Her agent (map 16.38.6 and 16.38.10): one turn of a persistent session over the connector with tools, bounded per wake and
//! per day.
//!
//! `step` owns one agent turn: the loop, its bounds and the session's freshness. The drain hands it the wake's input (the
//! Persona's monologue, the waking lines, the receipts since her last wake) and the executors; each executor owns its tool's
//! effect and the receipt it returns. The model never writes a receipt: code does, one per tool call, and the receipt's JSON
//! is the `ToolResult` the model reads. Every call, receipt and discard is a row in her trace (`Ledger`), and the trace is
//! the record. Her tools are `say`, `read`, `shell` and `request_tool` (`say`, `read`, `shell`, `request_tool` below), and what
//! her agent's receipts say is what she is told at her next wake (`outcome::told`); the session (`FileSession`) is a cache of her agent's turns and is discarded the moment the provider's cache
//! behind it is gone or cannot be trusted.
//!
//! The bounds are enforced here, before each call: tool calls and model calls per turn, spend per wake (summed across its turns), and spend per Mind per UTC
//! day. The day's spend is read back from her trace's `call` rows and priced by the tuning's table, so it survives a restart
//! and no other store holds it. Past a bound the loop ends with a `cap` receipt; a call is never made past one.
//!
//! The day's sum fails closed. A `call` row is written before its call is made, holding the call's place in the day at the
//! worst case (`unmetered_usd`, its own tuning); a `settle` row after it names the usage, and the call is priced by that
//! instead. So a trace that cannot be read, or cannot take the `call` row, makes no call; a `settle` row that cannot be
//! written ends the wake with its call still at the worst case; and a call whose usage is not known, a failed one that
//! reports none included, is charged the worst case and never nothing.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Utc};
use cultcache_rs::{CultCache, DatabaseEntry, SingleFileMessagePackBackingStore};
use model_connector::{CacheRetention, InputItem, StopReason, ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::narrate::{Failed, KitModel, Spent, StepRequest, Stepped, ToolCall};
use super::tuning::{AgentTuning, CACHE_MARGIN_S};
use crate::persona::Trace;

pub(crate) mod read;
pub(crate) mod request_tool;
pub(crate) mod say;
pub(crate) mod shell;

/// The connector, as the loop calls it: `KitModel` live, a script in a test.
pub trait Steps {
    fn step(&self, request: StepRequest<'_>) -> std::result::Result<Stepped, Failed>;
}

impl<T: Steps + ?Sized> Steps for std::rc::Rc<T> {
    fn step(&self, request: StepRequest<'_>) -> std::result::Result<Stepped, Failed> {
        (**self).step(request)
    }
}

impl Steps for KitModel {
    fn step(&self, request: StepRequest<'_>) -> std::result::Result<Stepped, Failed> {
        KitModel::step(self, request)
    }
}

/// What became of one tool call, said by the executor and never by the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The effect happened.
    Ok,
    /// The tool's owner declined it, with a reason in the fields.
    Refused,
    /// It was tried and failed.
    Error,
    /// It was handed over and no answer is known: it may or may not have happened.
    Unknown,
    /// It was not sent.
    NotSent,
    /// The loop's bound stopped it, or the loop itself.
    Cap,
}

/// One tool call's receipt: the tool, its status and its fields. There is no way to make one without a status, and the
/// fields are private, so a receipt is built by `new` or not at all. Each example below is complete, so that privacy is the one
/// thing it can fail on: a literal that names every field, a read of a field and a write to one.
///
/// ```compile_fail
/// use mind_body::projection::agent::{Receipt, Status};
/// let _ = Receipt { tool: "say".into(), status: Status::Ok, fields: Default::default() };
/// ```
///
/// ```compile_fail
/// use mind_body::projection::agent::{Receipt, Status};
/// let receipt = Receipt::new("say", Status::Ok, serde_json::json!({}));
/// let _ = receipt.status;
/// ```
///
/// ```compile_fail
/// use mind_body::projection::agent::{Receipt, Status};
/// let mut receipt = Receipt::new("say", Status::Ok, serde_json::json!({}));
/// receipt.status = Status::Refused;
/// ```
///
/// The same lines compile once they go through the methods:
///
/// ```
/// use mind_body::projection::agent::{Receipt, Status};
/// let receipt = Receipt::new("say", Status::Ok, serde_json::json!({}));
/// assert_eq!((receipt.tool(), receipt.status()), ("say", Status::Ok));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    tool: String,
    status: Status,
    fields: Map<String, Value>,
}

impl Receipt {
    /// `fields` is a JSON object; any other value is kept under `detail`.
    pub fn new(tool: impl Into<String>, status: Status, fields: Value) -> Self {
        let fields = match fields {
            Value::Object(map) => map,
            Value::Null => Map::new(),
            other => Map::from_iter([("detail".to_owned(), other)]),
        };
        Self { tool: tool.into(), status, fields }
    }

    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn fields(&self) -> &Map<String, Value> {
        &self.fields
    }

    /// The receipt as it is written to her trace and as the model reads it.
    pub fn json(&self) -> Value {
        json!({ "tool": self.tool, "status": self.status, "fields": self.fields })
    }
}

/// One tool's owner: it defines the tools it runs and runs each call it is handed, answering with a receipt.
pub trait Executor {
    fn definitions(&self) -> Vec<ToolDefinition>;
    fn run(&self, call: &ToolCall) -> Receipt;
}

/// A call's arguments as its tool takes them, or the receipt that refuses them: arguments the model wrote are never guessed at.
pub(crate) fn arguments<T: serde::de::DeserializeOwned>(call: &ToolCall) -> std::result::Result<T, Receipt> {
    serde_json::from_str(&call.arguments).map_err(|fault| Receipt::new(&call.name, Status::Refused, json!({ "why": format!("the arguments do not fit the tool: {fault}") })))
}

/// What a fresh session is seeded with beyond the wake's input (ruling `candidate-actions-lived`): her live intentions that are
/// ready and unexpired, one line each, or nothing. A kept session already carries what she meant; nothing checks them afterwards.
pub(crate) fn ready_intentions(state: &Value, now: DateTime<Utc>) -> String {
    let lines: Vec<String> = state["candidateActions"]["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|action| action["customActionType"] == "intention" && action["status"] == "active" && action["readiness"] == "ready")
        .filter(|action| action["expiresAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).is_none_or(|at| at.with_timezone(&Utc) > now))
        .filter_map(|action| action["summary"].as_str().map(str::trim).filter(|summary| !summary.is_empty()).map(|summary| format!("- {summary}")))
        .collect();
    if lines.is_empty() { String::new() } else { format!("What she means to do, and is ready to:
{}

", lines.join("
")) }
}

/// Her trace as the loop sees it: her agent's rows, read back and appended. The drain's `TraceLedger` is the live one.
pub trait Ledger {
    /// Every agent row, oldest first.
    fn rows(&self) -> Result<Vec<Value>>;
    /// Writes `row`, stamping it with its place (`seq`), and answers that place: a place is never held by two rows, so it can name one.
    fn append(&self, row: Value) -> Result<u64>;
}

/// The agent's rows in her trace: each is a record with an `agent` field naming its kind (`call`, `receipt`,
/// `session_discarded`), a `seq` (the place it holds in her trace) and the time it was made. None of them is a wake record (`turn::is_wake`).
pub struct TraceLedger<'a> {
    trace: &'a dyn Trace,
    stem: String,
}

impl<'a> TraceLedger<'a> {
    /// `stem` makes the records' keys: `<stem>-g<place>`.
    pub fn new(trace: &'a dyn Trace, stem: impl Into<String>) -> Self {
        Self { trace, stem: stem.into() }
    }
}

impl Ledger for TraceLedger<'_> {
    fn rows(&self) -> Result<Vec<Value>> {
        Ok(self.trace.records()?.into_iter().filter(|record| record.get("agent").is_some()).collect())
    }

    fn append(&self, mut row: Value) -> Result<u64> {
        let place = self.trace.records()?.len() as u64;
        row["seq"] = json!(place);
        self.trace.record(&format!("{}-g{place}", self.stem), &row)?;
        Ok(place)
    }
}

/// Her agent session: the conversation verbatim, what it was built under, and the last call's cost.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub items: Vec<InputItem>,
    /// SHA-256 of the instructions, the tool definitions and the model.
    pub digest: String,
    pub retention: CacheRetention,
    pub created_at: DateTime<Utc>,
    pub last_call_at: DateTime<Utc>,
    pub last_usage: Option<Spent>,
}

/// The session's one row in its store.
#[derive(Clone, Debug, PartialEq, DatabaseEntry)]
#[cultcache(type = "eureka.persona.agent_session.v1", schema = "PersonaAgentSession")]
struct SessionRow {
    #[cultcache(key = 0)]
    value: Value,
}

const SESSION_KEY: &str = "session";

/// The session in a CultCache single-file store (`agent-session.cc` under the unit's state directory), written only by the drain.
pub struct FileSession {
    path: PathBuf,
}

impl FileSession {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn open(&self) -> Result<CultCache> {
        let mut cache = CultCache::new();
        cache.register_entry_type::<SessionRow>()?;
        cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&self.path))?;
        cache.pull_all_backing_stores()?;
        Ok(cache)
    }

    /// The session, or none when there is none. A store that cannot be read, or holds a session that does not decode, is an error.
    pub fn load(&self) -> Result<Option<Session>> {
        match self.open()?.get::<SessionRow>(SESSION_KEY)? {
            Some(row) => Ok(Some(serde_json::from_value(row.value)?)),
            None => Ok(None),
        }
    }

    pub fn save(&self, session: &Session) -> Result<()> {
        self.open()?.put(SESSION_KEY, &SessionRow { value: serde_json::to_value(session)? })?;
        Ok(())
    }

    /// Forget the session. Nothing to forget is no error, and a store that cannot be opened is removed whole: it holds nothing else.
    pub fn discard(&self) -> Result<()> {
        if self.open().and_then(|mut cache| cache.delete::<SessionRow>(SESSION_KEY).map(|_| ())).is_ok() {
            return Ok(());
        }
        match std::fs::remove_file(&self.path) {
            Err(fault) if fault.kind() != std::io::ErrorKind::NotFound => Err(fault.into()),
            _ => Ok(()),
        }
    }
}

/// What stopped a loop at a bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    ToolCalls,
    ModelCalls,
    WakeSpend,
    DaySpend,
}

impl Cap {
    fn name(self) -> &'static str {
        match self {
            Self::ToolCalls => "tool_calls",
            Self::ModelCalls => "model_calls",
            Self::WakeSpend => "wake_usd",
            Self::DaySpend => "day_usd",
        }
    }
}

/// How the turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The model ended its turn.
    EndTurn,
    /// A bound stopped it; the cap receipt is in `receipts` and in her trace.
    Cap(Cap),
    /// The turn could not go on. The connector's own failure, kept whole: its `outage` says whether it is a strike.
    Failed(Failed),
}

/// One agent turn: what it ended on, its last words, the receipts it earned in order, and what it used.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub ended: Ended,
    pub text: String,
    pub receipts: Vec<Receipt>,
    pub model_calls: usize,
    pub tool_calls: usize,
    pub usd: f64,
}

/// What the loop runs on. `clock` is read for every time it stamps or compares.
pub struct Agent<'a> {
    pub model: &'a dyn Steps,
    pub session: &'a FileSession,
    pub executors: &'a [&'a dyn Executor],
    pub ledger: &'a dyn Ledger,
    pub bounds: &'a AgentTuning,
    pub clock: &'a dyn Fn() -> DateTime<Utc>,
}

/// One turn's offering. `id` is the turn's identity, `{wake}-t{k}`: request ids and the agent rows' `wake` derive from it, so no two
/// model calls of one Mind share an id; `wake` is the wake's, whose turns' spend the wake's cap is read across. `instructions`
/// are fixed. `opening` is the wake's own beginning (the narration and her prose), given before `input` on the wake's first turn and
/// whenever the session starts fresh, so a session reseeded mid-wake is never given the bare lines. `fresh` is what a fresh session is
/// seeded with before it (`ready_intentions`). `input` is the turn's own lines.
pub struct Wake<'a> {
    pub id: &'a str,
    pub wake: &'a str,
    pub instructions: &'a str,
    pub opening: &'a str,
    pub input: &'a str,
    pub fresh: &'a str,
    pub first: bool,
}

/// Her agent's instructions: fixed, naming her. Her prose is hers, and what is said aloud is hers to say, in her words
/// where she gave them; the agent carries no persona text of its own (`say-in-her-words`).
pub fn instructions(name: &str) -> String {
    format!(
        "You act for {name}. Each wake you are given what {name} has just lived and thought, in her own prose, with the lines that woke her and what came of her last acts. \
You act for her only through your tools; each tool call is answered with a receipt, and the receipt is the only truth about what happened. \
While she is awake more lines may reach her; each arrives as a new message, and is what she has just heard. \
Her prose is hers: do not rewrite it and do not speak as yourself. What is said aloud in chat is hers to say: when you say something, use her own words where her prose gave them, and add no voice of your own. \
When nothing needs doing, end your turn without acting."
    )
}

/// Runs one agent turn. Day cap first, then the session's freshness, then the loop; see the module's text. A bug in the
/// caller (two executors defining one tool, an empty input) is an `Err`; everything the world does, her own trace
/// failing included, is in `Turn::ended`.
pub fn step(agent: &Agent<'_>, wake: &Wake<'_>) -> Result<Turn> {
    if wake.input.trim().is_empty() && !(wake.first && !wake.opening.trim().is_empty()) {
        bail!("a wake with no input");
    }
    let mut tools: Vec<ToolDefinition> = Vec::new();
    let mut owners: Vec<(String, usize)> = Vec::new();
    for (at, executor) in agent.executors.iter().enumerate() {
        for definition in executor.definitions() {
            if owners.iter().any(|(name, _)| *name == definition.name) {
                bail!("two executors define the tool {}", definition.name);
            }
            owners.push((definition.name.clone(), at));
            tools.push(definition);
        }
    }
    let digest = digest_of(&agent.bounds.model, wake.instructions, &tools);
    let mut run = Run { agent, wake, receipts: Vec::new(), usd: 0.0, model_calls: 0, tool_calls: 0, text: String::new() };
    let ended = drive(&mut run, &tools, &owners, &digest).unwrap_or_else(Ended::Failed);
    Ok(run.turn(ended))
}

/// The loop. A fault in her own trace or session store is an `Err` from anywhere in it, and ends the turn: no call is made
/// that her trace has not first been able to record (the `call` row written before it).
fn drive(run: &mut Run<'_>, tools: &[ToolDefinition], owners: &[(String, usize)], digest: &str) -> std::result::Result<Ended, Failed> {
    let (agent, wake) = (run.agent, run.wake);
    let bounds = agent.bounds;
    let now = (agent.clock)();
    let rows = agent.ledger.rows().map_err(|fault| ledger_failed(&fault))?;
    let day_before = day_usd(&rows, now, bounds);
    let wake_before = wake_usd(&rows, wake.wake, bounds);
    if day_before >= bounds.day_usd {
        return run.cap(Cap::DaySpend, day_before);
    }

    // The session as it stands, or the reason it cannot be trusted.
    let kept = match agent.session.load() {
        Ok(Some(held)) => match stale(&held, digest, now, bounds) {
            Some(why) => {
                run.discard(why)?;
                None
            }
            None => Some(held),
        },
        Ok(None) => None,
        Err(_) => {
            run.discard("unreadable")?;
            None
        }
    };
    let created_at = kept.as_ref().map_or(now, |held| held.created_at);
    let mut last_usage = kept.as_ref().and_then(|held| held.last_usage.clone());
    // The prefix the provider is expected to hold for the next call: what the last call sent, when the session is kept.
    let mut warm_prefix = last_usage.as_ref().map_or(0, prompt_tokens);
    // A session that starts fresh, at any turn of the wake, is seeded with her intentions and this wake's opening before the lines; a kept one
    // had both when its wake began, and takes the opening again only on the wake's first turn.
    let text = format!("{}{}{}", if kept.is_none() { wake.fresh } else { "" }, if kept.is_none() || wake.first { wake.opening } else { "" }, wake.input);
    let mut items = kept.map_or_else(Vec::new, |held| held.items);
    items.push(InputItem::UserText { text });

    let conversation = format!("agent-{}", created_at.timestamp());
    let mut cold = false;
    let ended = loop {
        if run.model_calls >= bounds.model_calls {
            break run.cap(Cap::ModelCalls, bounds.model_calls as f64)?;
        }
        if wake_before + run.usd >= bounds.wake_usd {
            break run.cap(Cap::WakeSpend, wake_before + run.usd)?;
        }
        if day_before + run.usd >= bounds.day_usd {
            break run.cap(Cap::DaySpend, day_before + run.usd)?;
        }
        let request_id = format!("{}-m{}", wake.id, run.model_calls + 1);
        // The row comes first: it holds the call's place in the day's spend at the worst case, and a trace that cannot take it is a call not made.
        let reserved = run.record(json!({ "agent": "call", "at": (agent.clock)().to_rfc3339(), "wake": wake.id, "call": request_id, "model": bounds.model }))?;
        let answer = agent.model.step(StepRequest { request_id: &request_id, conversation_id: &conversation, model: &bounds.model, instructions: wake.instructions, tools, input: items.clone(), retention: Some(bounds.retention), schema: None });
        let stepped = match answer {
            Ok(stepped) => stepped,
            Err(failed) => {
                // A failure that reports no usage is charged at the worst case, never at nothing.
                let usd = failed.usage.as_ref().map_or_else(|| unmetered_usd(bounds), |usage| charge(bounds, usage));
                run.usd += usd;
                run.record(json!({ "agent": "settle", "at": (agent.clock)().to_rfc3339(), "wake": wake.id, "call": request_id, "reserved": reserved, "usage": failed.usage, "usd": usd, "failed": failed.reason }))?;
                return Ok(Ended::Failed(failed));
            }
        };
        run.model_calls += 1;
        let cost = charge(bounds, &stepped.usage);
        run.usd += cost;
        let at = (agent.clock)();
        run.record(json!({ "agent": "settle", "at": at.to_rfc3339(), "wake": wake.id, "call": request_id, "reserved": reserved, "usage": stepped.usage, "usd": cost, "stop": format!("{:?}", stepped.stop) }))?;
        // Observed: a prefix the provider should hold was read as nothing, so the cache is gone. The wake finishes on what it has.
        if warm_prefix >= bounds.cache_min_tokens && stepped.usage.cache_read_tokens == 0 {
            cold = true;
        }
        warm_prefix = prompt_tokens(&stepped.usage);
        last_usage = Some(stepped.usage.clone());
        items.extend(stepped.items.iter().cloned());
        if !stepped.text.is_empty() {
            run.text.clone_from(&stepped.text);
        }
        let held = |items: &[InputItem]| Session { items: items.to_vec(), digest: digest.to_owned(), retention: bounds.retention, created_at, last_call_at: at, last_usage: last_usage.clone() };
        agent.session.save(&held(&items)).map_err(|fault| ledger_failed(&fault))?;
        match (stepped.stop, stepped.calls.is_empty()) {
            (StopReason::EndTurn, true) => break Ended::EndTurn,
            (StopReason::ToolUse, false) => {}
            (stop, _) => {
                // A stop the loop cannot continue from, or a tool call cut short: nothing in the session can be trusted past it.
                run.discard("stopped")?;
                return Ok(Ended::Failed(Failed { reason: format!("the agent's turn ended early: {stop:?}"), outage: false, usage: None }));
            }
        }
        let mut over = false;
        for call in &stepped.calls {
            let receipt = if run.tool_calls >= bounds.tool_calls {
                over = true;
                Receipt::new(&call.name, Status::Cap, json!({ "cap": Cap::ToolCalls.name(), "limit": bounds.tool_calls }))
            } else {
                run.tool_calls += 1;
                match owners.iter().find(|(name, _)| *name == call.name) {
                    Some((_, at)) => agent.executors[*at].run(call),
                    None => Receipt::new(&call.name, Status::Refused, json!({ "reason": "no such tool" })),
                }
            };
            // A receipt that cannot be written ends the turn with its call lacking a result in the session: the next start discards it.
            run.receipt(receipt.clone())?;
            items.push(InputItem::ToolResult { call_id: call.call_id.clone(), output: receipt.json().to_string() });
        }
        agent.session.save(&held(&items)).map_err(|fault| ledger_failed(&fault))?;
        if over {
            break run.cap(Cap::ToolCalls, bounds.tool_calls as f64)?;
        }
    };
    if cold {
        run.discard("cache_miss")?;
    }
    Ok(ended)
}

/// The loop's running account: what the turn has earned and spent so far.
struct Run<'a> {
    agent: &'a Agent<'a>,
    wake: &'a Wake<'a>,
    receipts: Vec<Receipt>,
    usd: f64,
    model_calls: usize,
    tool_calls: usize,
    text: String,
}

impl Run<'_> {
    /// One row in her trace; a trace that cannot take it is the turn's failure.
    fn record(&self, row: Value) -> std::result::Result<u64, Failed> {
        self.agent.ledger.append(row).map_err(|fault| ledger_failed(&fault))
    }

    /// A receipt is a row in her trace first, and then the turn's.
    fn receipt(&mut self, receipt: Receipt) -> std::result::Result<(), Failed> {
        self.record(json!({ "agent": "receipt", "at": (self.agent.clock)().to_rfc3339(), "wake": self.wake.id, "receipt": receipt.json() }))?;
        self.receipts.push(receipt);
        Ok(())
    }

    /// The bound that ended the loop, as a `cap` receipt of the loop's own.
    fn cap(&mut self, cap: Cap, reached: f64) -> std::result::Result<Ended, Failed> {
        self.receipt(Receipt::new("agent", Status::Cap, json!({ "cap": cap.name(), "reached": reached })))?;
        Ok(Ended::Cap(cap))
    }

    /// Forget the session, and say why in her trace.
    fn discard(&mut self, why: &str) -> std::result::Result<(), Failed> {
        self.agent.session.discard().map_err(|fault| ledger_failed(&fault))?;
        self.record(json!({ "agent": "session_discarded", "at": (self.agent.clock)().to_rfc3339(), "wake": self.wake.id, "why": why })).map(drop)
    }

    fn turn(self, ended: Ended) -> Turn {
        Turn { ended, text: self.text, receipts: self.receipts, model_calls: self.model_calls, tool_calls: self.tool_calls, usd: self.usd }
    }
}

fn ledger_failed(fault: &anyhow::Error) -> Failed {
    // Her own store failed, not the world: nothing about it is a strike against a line.
    Failed { reason: format!("the agent's record could not be written: {fault:#}"), outage: true, usage: None }
}

/// The tokens a call sent as its prompt, whether read from the cache, written to it or plain.
fn prompt_tokens(usage: &Spent) -> u64 {
    usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens
}

/// What `usage` costs, USD, by the tuning's table; cache writes at the rate of the retention the session asks for.
fn price(bounds: &AgentTuning, usage: &Spent) -> f64 {
    let price = bounds.price(&usage.model);
    let million = 1_000_000.0;
    (usage.input_tokens as f64 * price.input + usage.output_tokens as f64 * price.output + usage.cache_read_tokens as f64 * price.cache_read + usage.cache_write_tokens as f64 * price.cache_write(bounds.retention)) / million
}

/// What a call costs that no usage is known for: `agent.unmetered_usd`, the dearest a call can be taken to cost. It is not the wake's cap: a wake may
/// spend a dollar over many calls, and one call cut off by a brake is not charged a dollar of the day for it. Every price that cannot be read from
/// her trace is this, so a trace that fails never lowers the day's sum.
fn unmetered_usd(bounds: &AgentTuning) -> f64 {
    bounds.unmetered_usd
}

/// What a call that reported `usage` is charged: its price, or `unmetered_usd` when it reports no token at all. A call that
/// was paid for never reports zero, so a zero is a count that cannot be believed, and a call is never free.
fn charge(bounds: &AgentTuning, usage: &Spent) -> f64 {
    if prompt_tokens(usage) + usage.output_tokens == 0 { unmetered_usd(bounds) } else { price(bounds, usage) }
}

/// The UTC day's spend so far, from the `call` rows of her trace dated `now`'s day (`spent`). A row whose time does not read counts as today's.
pub(crate) fn day_usd(rows: &[Value], now: DateTime<Utc>, bounds: &AgentTuning) -> f64 {
    spent(rows, bounds, |row| row["at"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).is_none_or(|at| at.with_timezone(&Utc).date_naive() == now.date_naive()))
}

/// What the wake `wake` has spent so far, across all its turns: the `call` rows whose `wake` is one of its turns' ids (`{wake}-t{k}`),
/// priced as the day's are.
pub(crate) fn wake_usd(rows: &[Value], wake: &str, bounds: &AgentTuning) -> f64 {
    let turns = format!("{wake}-t");
    spent(rows, bounds, |row| row["wake"].as_str().is_some_and(|id| id.starts_with(&turns)))
}

/// The spend of the `call` rows `keep` takes. A call row is priced by its own usage, or by the `settle` row that names it: the
/// settle's `reserved` is the call row's `seq`, its place in her trace, which no other row holds, where a call id repeats when a
/// wake is retried under its id. A call with neither, or with a usage that does not read or counts no token, is `unmetered_usd`.
fn spent(rows: &[Value], bounds: &AgentTuning, keep: impl Fn(&Value) -> bool) -> f64 {
    let settled: BTreeMap<u64, &Value> = rows.iter().filter(|row| row["agent"] == "settle").filter_map(|row| Some((row["reserved"].as_u64()?, row))).collect();
    rows.iter()
        .filter(|row| row["agent"] == "call")
        .filter(|row| keep(row))
        .map(|row| {
            let usage = if row.get("usage").is_some() { &row["usage"] } else { row["seq"].as_u64().and_then(|place| settled.get(&place)).map_or(&Value::Null, |settle| &settle["usage"]) };
            serde_json::from_value::<Spent>(usage.clone()).map_or_else(|_| unmetered_usd(bounds), |usage| charge(bounds, &usage))
        })
        .sum()
}

/// When `now`'s UTC day ends: the next UTC midnight, the moment `day_usd` counts from nothing again.
pub(crate) fn day_ends(now: DateTime<Utc>) -> DateTime<Utc> {
    (now.date_naive() + chrono::Days::new(1)).and_time(chrono::NaiveTime::MIN).and_utc()
}

fn digest_of(model: &str, instructions: &str, tools: &[ToolDefinition]) -> String {
    let mut hash = Sha256::new();
    for part in [model, instructions] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    for tool in tools {
        for part in [&tool.name, &tool.description, &tool.parameters_json] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
    }
    hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Why a kept session may not be used, or none: a tool call with no result (a start was killed between), a digest that is
/// no longer this agent's, a cache that has run out or is about to, and a prompt grown past what is kept.
fn stale(session: &Session, digest: &str, now: DateTime<Utc>, bounds: &AgentTuning) -> Option<&'static str> {
    let orphan = session.items.iter().any(|item| match item {
        InputItem::ToolCall { call_id, .. } => !session.items.iter().any(|other| matches!(other, InputItem::ToolResult { call_id: answered, .. } if answered == call_id)),
        _ => false,
    });
    if orphan {
        return Some("orphan_tool_call");
    }
    if session.digest != digest {
        return Some("digest");
    }
    let life = i64::try_from(bounds.ttl(session.retention).saturating_sub(CACHE_MARGIN_S)).unwrap_or(i64::MAX);
    if now - session.last_call_at > Duration::seconds(life) {
        return Some("ttl");
    }
    if session.last_usage.as_ref().is_some_and(|usage| prompt_tokens(usage) > bounds.max_session_tokens) {
        return Some("too_long");
    }
    None
}

#[cfg(test)]
mod tests;
