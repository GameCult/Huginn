use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use chrono::TimeZone;

use super::*;
use crate::persona::{FileTrace, TraceView};

const MODEL: &str = "claude-sonnet-5-5";

fn noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 29, 12, 0, 0).unwrap()
}

fn usage(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Spent {
    Spent { model: MODEL.into(), input_tokens: input, output_tokens: output, cache_read_tokens: cache_read, cache_write_tokens: cache_write, reasoning_tokens: None }
}

fn small() -> Spent {
    usage(100, 20, 0, 0)
}

fn asks(call_id: &str, tool: &str, spent: Spent) -> std::result::Result<Stepped, Failed> {
    let call = ToolCall { call_id: call_id.into(), name: tool.into(), arguments: "{}".into() };
    Ok(Stepped { items: vec![InputItem::ToolCall { call_id: call.call_id.clone(), name: call.name.clone(), arguments: call.arguments.clone() }], text: String::new(), calls: vec![call], stop: StopReason::ToolUse, usage: spent })
}

fn ends(text: &str, spent: Spent) -> std::result::Result<Stepped, Failed> {
    Ok(Stepped { items: vec![InputItem::AssistantText { text: text.into() }], text: text.into(), calls: vec![], stop: StopReason::EndTurn, usage: spent })
}

/// The connector as a script: each call answers the next entry and keeps the conversation it was sent.
struct Script {
    answers: RefCell<VecDeque<std::result::Result<Stepped, Failed>>>,
    seen: RefCell<Vec<Vec<InputItem>>>,
    ids: RefCell<Vec<String>>,
    conversations: RefCell<Vec<String>>,
}

impl Script {
    fn new(answers: Vec<std::result::Result<Stepped, Failed>>) -> Self {
        Self { answers: RefCell::new(answers.into()), seen: RefCell::default(), ids: RefCell::default(), conversations: RefCell::default() }
    }

    /// A model that asks `tool` on every call, whatever it is told.
    fn endless(tool: &str, calls: usize) -> Self {
        Self::new((0..calls).map(|at| asks(&format!("c{at}"), tool, small())).collect())
    }
}

impl Steps for Script {
    fn step(&self, request: StepRequest<'_>) -> std::result::Result<Stepped, Failed> {
        self.seen.borrow_mut().push(request.input.clone());
        self.ids.borrow_mut().push(request.request_id.to_owned());
        self.conversations.borrow_mut().push(request.conversation_id.to_owned());
        assert!(!request.tools.is_empty() && request.retention.is_some(), "the loop always sends its tools and asks for the cache");
        self.answers.borrow_mut().pop_front().expect("the loop called the model past the script")
    }
}

/// Two stub tools; each call is answered `ok` with the arguments echoed.
struct Stub {
    ran: RefCell<Vec<String>>,
    parameters: RefCell<String>,
    description: RefCell<String>,
}

impl Stub {
    fn new() -> Self {
        Self { ran: RefCell::default(), parameters: RefCell::new("{\"type\":\"object\"}".into()), description: RefCell::new("stub".into()) }
    }
}

impl Executor for Stub {
    fn definitions(&self) -> Vec<ToolDefinition> {
        ["alpha", "beta"].map(|name| ToolDefinition { name: name.into(), description: format!("the {name} {}", self.description.borrow()), parameters_json: self.parameters.borrow().clone() }).to_vec()
    }

    fn run(&self, call: &ToolCall) -> Receipt {
        self.ran.borrow_mut().push(call.name.clone());
        Receipt::new(&call.name, Status::Ok, json!({ "arguments": call.arguments }))
    }
}

#[derive(Default)]
struct Memory {
    rows: RefCell<Vec<Value>>,
    /// The kinds of row the trace refuses to write.
    refuses: RefCell<Vec<&'static str>>,
    unreadable: Cell<bool>,
}

impl Ledger for Memory {
    fn rows(&self) -> Result<Vec<Value>> {
        if self.unreadable.get() {
            bail!("the trace cannot be read");
        }
        Ok(self.rows.borrow().clone())
    }

    fn append(&self, mut row: Value) -> Result<u64> {
        if self.refuses.borrow().iter().any(|kind| row["agent"] == *kind) {
            bail!("the trace cannot be written");
        }
        let place = self.rows.borrow().len() as u64;
        row["seq"] = json!(place);
        self.rows.borrow_mut().push(row);
        Ok(place)
    }
}

impl Memory {
    fn kinds(&self, kind: &str) -> Vec<Value> {
        self.rows.borrow().iter().filter(|row| row["agent"] == kind).cloned().collect()
    }
}

struct Rig {
    dir: tempfile::TempDir,
    session: FileSession,
    ledger: Memory,
    stub: Stub,
    clock: Cell<DateTime<Utc>>,
    bounds: AgentTuning,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let session = FileSession::new(dir.path().join("agent-session.cc"));
        Self { dir, session, ledger: Memory::default(), stub: Stub::new(), clock: Cell::new(noon()), bounds: AgentTuning { wake_usd: 0.40, ..AgentTuning::default() } }
    }

    fn wake(&self, model: &Script, id: &str, instructions: &str, input: &str) -> Turn {
        let clock = || self.clock.get();
        let executors: [&dyn Executor; 1] = [&self.stub];
        let agent = Agent { model, session: &self.session, executors: &executors, ledger: &self.ledger, bounds: &self.bounds, clock: &clock };
        step(&agent, &Wake { id, wake: id, opening: "", first: true, instructions, input, fresh: "" }).unwrap()
    }

    fn run(&self, model: &Script, input: &str) -> Turn {
        self.wake(model, "w1", "You act for her.", input)
    }

    fn discards(&self) -> Vec<String> {
        self.ledger.kinds("session_discarded").iter().map(|row| row["why"].as_str().unwrap().to_owned()).collect()
    }
}

#[test]
fn t_a1_loop_runs_tool_calls() {
    let rig = Rig::new();
    let model = Script::new(vec![asks("c1", "alpha", small()), asks("c2", "beta", small()), ends("Done.", small())]);
    let turn = rig.run(&model, "She wants to know.");
    assert_eq!(turn.ended, Ended::EndTurn);
    assert_eq!((turn.model_calls, turn.tool_calls, turn.text.as_str()), (3, 2, "Done."));
    assert_eq!(turn.receipts.iter().map(|receipt| (receipt.tool(), receipt.status())).collect::<Vec<_>>(), [("alpha", Status::Ok), ("beta", Status::Ok)]);
    // Two receipts in her trace, and the ToolResults the model read are those receipts' JSON.
    let rows = rig.ledger.kinds("receipt");
    assert_eq!(rows.iter().map(|row| row["receipt"].clone()).collect::<Vec<_>>(), turn.receipts.iter().map(Receipt::json).collect::<Vec<_>>());
    let results: Vec<(String, String)> = rig.session.load().unwrap().unwrap().items.into_iter().filter_map(|item| if let InputItem::ToolResult { call_id, output } = item { Some((call_id, output)) } else { None }).collect();
    assert_eq!(results, [("c1".to_owned(), turn.receipts[0].json().to_string()), ("c2".to_owned(), turn.receipts[1].json().to_string())]);
    // The model's third call saw both results, in order, after its own calls.
    let third = &model.seen.borrow()[2];
    assert!(matches!(third.as_slice(), [InputItem::UserText { .. }, InputItem::ToolCall { .. }, InputItem::ToolResult { .. }, InputItem::ToolCall { .. }, InputItem::ToolResult { .. }]));
    assert_eq!((rig.ledger.kinds("call").len(), rig.ledger.kinds("settle").len()), (3, 3), "each call is reserved before it is made and settled after");
    assert_eq!(*model.ids.borrow(), ["w1-m1", "w1-m2", "w1-m3"]);
}

#[test]
fn t_a1_an_unknown_tool_is_refused_not_run() {
    let rig = Rig::new();
    let model = Script::new(vec![asks("c1", "nope", small()), ends("Ok.", small())]);
    let turn = rig.run(&model, "x");
    assert_eq!((turn.receipts[0].status(), turn.receipts[0].tool()), (Status::Refused, "nope"));
    assert!(rig.stub.ran.borrow().is_empty());
}

#[test]
fn t_a1_tool_cap() {
    let rig = Rig::new();
    let model = Script::endless("alpha", 10);
    let turn = rig.run(&model, "x");
    assert_eq!(turn.ended, Ended::Cap(Cap::ToolCalls));
    assert_eq!(rig.stub.ran.borrow().len(), 8, "eight tool calls ran and no ninth");
    assert_eq!(turn.model_calls, 9, "the ninth ask was answered with a cap, not run");
    let statuses: Vec<Status> = turn.receipts.iter().map(Receipt::status).collect();
    assert_eq!(statuses, [vec![Status::Ok; 8], vec![Status::Cap, Status::Cap]].concat(), "the refused ninth call and the loop's own cap receipt");
    assert_eq!(turn.receipts.last().unwrap().tool(), "agent");
    assert_eq!(turn.receipts.last().unwrap().fields()["cap"], "tool_calls");
    // The session still holds a result for every call it holds.
    assert!(stale(&rig.session.load().unwrap().unwrap(), &digest_of(MODEL, "You act for her.", &rig.stub.definitions()), noon(), &rig.bounds).is_none());
}

#[test]
fn t_a1_model_call_cap_and_wake_spend_cap() {
    let mut rig = Rig::new();
    rig.bounds.model_calls = 2;
    let model = Script::endless("alpha", 5);
    let turn = rig.run(&model, "x");
    assert_eq!((turn.ended, turn.model_calls), (Ended::Cap(Cap::ModelCalls), 2));
    assert_eq!(model.seen.borrow().len(), 2, "no third call");

    let rig = Rig::new();
    // 50k output tokens at $10 a million is $0.50: past the wake's $0.40 after one call.
    let model = Script::new(vec![asks("c1", "alpha", usage(10, 50_000, 0, 0))]);
    let turn = rig.run(&model, "x");
    assert_eq!((turn.ended, turn.model_calls, turn.tool_calls), (Ended::Cap(Cap::WakeSpend), 1, 1));
    assert!(turn.usd > 0.40);
    assert_eq!(turn.receipts.last().unwrap().fields()["cap"], "wake_usd");
}

#[test]
fn t_a1_day_cap() {
    let rig = Rig::new();
    // 1.505M input tokens at $2 a million is $3.01, today.
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_505_000, 0, 0, 0) })).unwrap();
    let model = Script::new(vec![]);
    let turn = rig.run(&model, "x");
    assert_eq!(turn.ended, Ended::Cap(Cap::DaySpend));
    assert!(model.seen.borrow().is_empty(), "no call was made");
    assert_eq!(turn.receipts[0].status(), Status::Cap);
    assert_eq!(rig.ledger.kinds("receipt").len(), 1, "and the cap is recorded");
    assert!(rig.session.load().unwrap().is_none(), "a capped wake leaves no session behind");

    // Yesterday's spend and the same sum under the cap do not stop her.
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": (noon() - Duration::days(1)).to_rfc3339(), "usage": usage(5_000_000, 0, 0, 0) })).unwrap();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_490_000, 0, 0, 0) })).unwrap();
    let turn = rig.run(&Script::new(vec![ends("Fine.", small())]), "x");
    assert_eq!(turn.ended, Ended::EndTurn);

    // The sum rolls in what the wake itself spends: $2.99 behind her, then a call of about $0.04 reaches $3.03 and stops the next one.
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_495_000, 0, 0, 0) })).unwrap();
    let turn = rig.run(&Script::new(vec![asks("c1", "alpha", usage(20_000, 0, 0, 0))]), "x");
    assert_eq!(turn.ended, Ended::Cap(Cap::DaySpend));
    assert_eq!(turn.tool_calls, 1);
}

#[test]
fn t_a1_day_cap_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let trace = FileTrace::new(dir.path().join("trace.cc"));
    let session = FileSession::new(dir.path().join("agent-session.cc"));
    let (bounds, stub) = (AgentTuning { wake_usd: 0.40, ..AgentTuning::default() }, Stub::new());
    let clock = noon;
    let executors: [&dyn Executor; 1] = [&stub];
    // One expensive wake: 400k output tokens at $10 a million is $4.00.
    {
        let ledger = TraceLedger::new(&trace, "w1");
        let agent = Agent { model: &Script::new(vec![ends("Long.", usage(10, 400_000, 0, 0))]), session: &session, executors: &executors, ledger: &ledger, bounds: &bounds, clock: &clock };
        assert_eq!(step(&agent, &Wake { id: "w1", wake: "w1", opening: "", first: true, instructions: "i", input: "x", fresh: "" }).unwrap().ended, Ended::EndTurn);
    }
    // A restart: nothing of the first run is held but her trace and the session file.
    let trace = FileTrace::new(dir.path().join("trace.cc"));
    let ledger = TraceLedger::new(&trace, "w2");
    let model = Script::new(vec![]);
    let agent = Agent { model: &model, session: &session, executors: &executors, ledger: &ledger, bounds: &bounds, clock: &clock };
    let turn = step(&agent, &Wake { id: "w2", wake: "w2", opening: "", first: true, instructions: "i", input: "y", fresh: "" }).unwrap();
    assert_eq!(turn.ended, Ended::Cap(Cap::DaySpend));
    assert!(model.seen.borrow().is_empty());
    // Her trace holds the call, its settlement and the cap as agent rows, and none of them is a wake record.
    let records = trace.records().unwrap();
    assert!(records.len() == 3 && records.iter().all(|record| record.get("agent").is_some() && !crate::projection::turn::is_wake(record)), "{records:?}");
}

#[test]
fn t_a1_session_persists_while_warm() {
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]), "one");
    rig.clock.set(noon() + Duration::minutes(58));
    let model = Script::new(vec![ends("Second.", usage(100, 5, 4900, 40))]);
    rig.wake(&model, "w2", "You act for her.", "two");
    assert_eq!(model.seen.borrow()[0], [InputItem::UserText { text: "one".into() }, InputItem::AssistantText { text: "First.".into() }, InputItem::UserText { text: "two".into() }]);
    assert!(rig.discards().is_empty());
    assert!(rig.session.load().unwrap().is_some());
}

#[test]
fn t_a1_session_ttl_discard() {
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]), "one");
    rig.clock.set(noon() + Duration::minutes(61));
    let model = Script::new(vec![ends("Second.", usage(5000, 5, 0, 0))]);
    rig.wake(&model, "w2", "You act for her.", "two");
    assert_eq!(model.seen.borrow()[0], [InputItem::UserText { text: "two".into() }], "the input starts fresh");
    assert_eq!(rig.discards(), ["ttl"]);

    // The short retention's table is shorter: five minutes less a minute.
    let mut rig = Rig::new();
    rig.bounds.retention = CacheRetention::Short;
    rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]), "one");
    rig.clock.set(noon() + Duration::seconds(250));
    let model = Script::new(vec![ends("Second.", usage(5000, 5, 0, 0))]);
    rig.wake(&model, "w2", "You act for her.", "two");
    assert_eq!(model.seen.borrow()[0].len(), 1);
    assert_eq!(rig.discards(), ["ttl"]);
}

#[test]
fn t_a1_cache_miss_discard() {
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]), "one");
    rig.clock.set(noon() + Duration::minutes(5));
    // The cached prefix was 5,000 tokens; the provider read none of it.
    let turn = rig.wake(&Script::new(vec![ends("Second.", usage(5000, 5, 0, 0))]), "w2", "You act for her.", "two");
    assert_eq!(turn.ended, Ended::EndTurn, "the wake finishes on the session it had");
    assert!(rig.session.load().unwrap().is_none(), "and the session is discarded at its end");
    assert_eq!(rig.discards(), ["cache_miss"]);

    // A read of some, or a prefix under the provider's minimum, is no miss.
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 400))]), "one");
    rig.wake(&Script::new(vec![ends("Second.", usage(500, 5, 0, 0))]), "w2", "You act for her.", "two");
    assert!(rig.session.load().unwrap().is_some() && rig.discards().is_empty(), "500 tokens is under the minimum");
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]), "one");
    rig.wake(&Script::new(vec![ends("Second.", usage(100, 5, 4900, 0))]), "w2", "You act for her.", "two");
    assert!(rig.session.load().unwrap().is_some() && rig.discards().is_empty());
}

#[test]
fn t_a1_a_miss_inside_a_wake_discards_at_its_end() {
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]), "one");
    // Second wake: the first call reads the cache, the second (after a tool) finds it gone.
    let model = Script::new(vec![asks("c1", "alpha", usage(100, 5, 4900, 40)), ends("Done.", usage(5100, 5, 0, 0))]);
    let turn = rig.wake(&model, "w2", "You act for her.", "two");
    assert_eq!((turn.ended, turn.tool_calls), (Ended::EndTurn, 1));
    assert_eq!(rig.discards(), ["cache_miss"]);
}

#[test]
fn t_a1_orphan_tool_call_discard() {
    let rig = Rig::new();
    let tools = rig.stub.definitions();
    let held = Session { items: vec![InputItem::UserText { text: "old".into() }, InputItem::ToolCall { call_id: "c9".into(), name: "alpha".into(), arguments: "{}".into() }], digest: digest_of(MODEL, "You act for her.", &tools), retention: CacheRetention::Long, created_at: noon(), last_call_at: noon(), last_usage: None };
    rig.session.save(&held).unwrap();
    let model = Script::new(vec![ends("Ok.", small())]);
    rig.run(&model, "new");
    assert_eq!(model.seen.borrow()[0], [InputItem::UserText { text: "new".into() }]);
    assert_eq!(rig.discards(), ["orphan_tool_call"]);
    // The same session with its result is kept.
    let mut whole = held.clone();
    whole.items.push(InputItem::ToolResult { call_id: "c9".into(), output: "{}".into() });
    rig.session.save(&whole).unwrap();
    let model = Script::new(vec![ends("Ok.", small())]);
    rig.wake(&model, "w2", "You act for her.", "newer");
    assert_eq!(model.seen.borrow()[0].len(), 4);
}

#[test]
fn t_a1_a_changed_agent_or_a_grown_prompt_discards() {
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", small())]), "one");
    let model = Script::new(vec![ends("Second.", small())]);
    rig.wake(&model, "w2", "A different agent.", "two");
    assert_eq!((model.seen.borrow()[0].len(), rig.discards()), (1, vec!["digest".to_owned()]));

    let mut rig = Rig::new();
    rig.bounds.max_session_tokens = 1000;
    rig.run(&Script::new(vec![ends("First.", usage(900, 5, 0, 200))]), "one");
    rig.wake(&Script::new(vec![ends("Second.", small())]), "w2", "You act for her.", "two");
    assert_eq!(rig.discards(), ["too_long"]);
}

#[test]
fn t_a1_an_unreadable_session_is_discarded_not_fatal() {
    let rig = Rig::new();
    std::fs::write(rig.dir.path().join("agent-session.cc"), b"not a store").unwrap();
    let model = Script::new(vec![ends("Ok.", small())]);
    assert_eq!(rig.run(&model, "x").ended, Ended::EndTurn);
    assert_eq!(rig.discards(), ["unreadable"]);
}

#[test]
fn t_a1_a_failed_call_keeps_its_outage_and_its_cost() {
    let rig = Rig::new();
    let cut = Failed { reason: "the provider failed the call: RateLimited".into(), outage: true, usage: Some(usage(1000, 0, 0, 0)) };
    let turn = rig.run(&Script::new(vec![Err(cut.clone())]), "x");
    assert_eq!(turn.ended, Ended::Failed(cut));
    assert!((turn.usd - 0.002).abs() < 1e-9);
    let (calls, settled) = (rig.ledger.kinds("call"), rig.ledger.kinds("settle"));
    assert_eq!((calls.len(), settled.len(), settled[0]["failed"].as_str()), (1, 1, Some("the provider failed the call: RateLimited")));
    assert!(rig.session.load().unwrap().is_none(), "a call that never came back left nothing to keep");
    // A retry of the same wake sends the input once.
    let model = Script::new(vec![ends("Ok.", small())]);
    rig.run(&model, "x");
    assert_eq!(model.seen.borrow()[0].len(), 1);
}

#[test]
fn t_a1_a_stop_the_loop_cannot_continue_from_is_a_failure_that_discards() {
    let rig = Rig::new();
    let mut cut = ends("Half a", small()).unwrap();
    cut.stop = StopReason::MaxOutputTokens;
    let turn = rig.run(&Script::new(vec![Ok(cut)]), "x");
    assert!(matches!(&turn.ended, Ended::Failed(failed) if failed.reason.contains("MaxOutputTokens") && !failed.outage), "{:?}", turn.ended);
    assert!(rig.session.load().unwrap().is_none());
}

#[test]
fn t_a1_receipt_status_required() {
    // The type check is the compile_fail example on `Receipt`; here, every status reads back in the receipt a model is shown.
    for status in [Status::Ok, Status::Refused, Status::Error, Status::Unknown, Status::NotSent, Status::Cap] {
        let json = Receipt::new("say", status, json!({ "room": "swarm" })).json();
        assert!(json["status"].is_string() && json["tool"] == "say" && json["fields"]["room"] == "swarm", "{json}");
    }
    assert_eq!(Receipt::new("say", Status::NotSent, json!({})).json()["status"], "not_sent");
    assert_eq!(Receipt::new("say", Status::Ok, json!("text")).fields()["detail"], "text");
}

#[test]
fn two_executors_may_not_define_one_tool() {
    let rig = Rig::new();
    let (first, second) = (Stub::new(), Stub::new());
    let executors: [&dyn Executor; 2] = [&first, &second];
    let clock = || noon();
    let model = Script::new(vec![]);
    let agent = Agent { model: &model, session: &rig.session, executors: &executors, ledger: &rig.ledger, bounds: &rig.bounds, clock: &clock };
    assert!(step(&agent, &Wake { id: "w", wake: "w", opening: "", first: true, instructions: "i", input: "x", fresh: "" }).is_err());
    assert!(step(&Agent { executors: &[&first], ..agent }, &Wake { id: "w", wake: "w", opening: "", first: true, instructions: "i", input: " ", fresh: "" }).is_err());
    assert!(step(&Agent { executors: &[&first], ..agent }, &Wake { id: "w", wake: "w", opening: "OPEN", first: false, instructions: "i", input: " ", fresh: "" }).is_err());
    let ok_model = Script::new(vec![ends("Ok.", small())]);
    assert!(step(&Agent { model: &ok_model, executors: &[&first], ..agent }, &Wake { id: "w", wake: "w", opening: "OPEN", first: true, instructions: "i", input: " ", fresh: "" }).is_ok());
}

#[test]
fn her_agent_is_named_and_carries_no_persona_of_its_own() {
    let text = instructions("Eureka");
    assert!(text.starts_with("You act for Eureka.") && text.contains("her own words where her prose gave them") && text.contains("more lines may reach her"));
}

fn near(left: f64, right: f64) -> bool {
    (left - right).abs() < 1e-9
}

fn day_of(rig: &Rig) -> f64 {
    day_usd(&rig.ledger.rows.borrow(), noon(), &rig.bounds)
}

// ---- The day cap fails closed.

#[test]
fn t_a1_a_trace_that_cannot_be_read_makes_no_call() {
    let rig = Rig::new();
    rig.ledger.unreadable.set(true);
    let model = Script::new(vec![]);
    let turn = rig.run(&model, "x");
    assert!(matches!(&turn.ended, Ended::Failed(failed) if failed.outage && failed.reason.contains("the trace cannot be read")), "{:?}", turn.ended);
    assert!(model.seen.borrow().is_empty() && turn.model_calls == 0 && rig.session.load().unwrap().is_none());
}

#[test]
fn t_a1_a_trace_that_cannot_take_the_call_row_makes_no_call() {
    let rig = Rig::new();
    rig.ledger.refuses.borrow_mut().push("call");
    let model = Script::new(vec![]);
    let turn = rig.run(&model, "x");
    assert!(matches!(&turn.ended, Ended::Failed(failed) if failed.outage), "{:?}", turn.ended);
    assert!(model.seen.borrow().is_empty(), "the model was not asked");
    assert!(near(turn.usd, 0.0) && rig.session.load().unwrap().is_none());
}

#[test]
fn t_a1_a_trace_that_cannot_take_a_cap_receipt_or_a_discard_is_a_failed_start() {
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_505_000, 0, 0, 0) })).unwrap();
    rig.ledger.refuses.borrow_mut().push("receipt");
    let turn = rig.run(&Script::new(vec![]), "x");
    assert!(matches!(turn.ended, Ended::Failed(_)), "a cap that cannot be recorded is not a quiet cap: {:?}", turn.ended);

    let rig = Rig::new();
    std::fs::write(rig.dir.path().join("agent-session.cc"), b"not a store").unwrap();
    rig.ledger.refuses.borrow_mut().push("session_discarded");
    let model = Script::new(vec![]);
    assert!(matches!(rig.run(&model, "x").ended, Ended::Failed(_)));
    assert!(model.seen.borrow().is_empty());
}

#[test]
fn t_a1_a_settle_row_that_cannot_be_written_ends_the_wake_and_keeps_the_worst_case() {
    // ledger-fail-call: the call came back, its row cannot be written. No tool runs, no further call is made, and the day
    // still holds the call at the wake cap, from the row written before it.
    let rig = Rig::new();
    rig.ledger.refuses.borrow_mut().push("settle");
    let model = Script::new(vec![asks("c1", "alpha", small()), ends("Never.", small())]);
    let turn = rig.run(&model, "x");
    assert!(matches!(&turn.ended, Ended::Failed(failed) if failed.outage && failed.reason.contains("could not be written")), "{:?}", turn.ended);
    assert_eq!((model.seen.borrow().len(), turn.tool_calls, rig.stub.ran.borrow().len()), (1, 0, 0));
    assert!(near(day_of(&rig), rig.bounds.wake_usd), "{}", day_of(&rig));
    assert!(turn.usd > 0.0, "what the wake spent is still counted");
}

#[test]
fn t_a1_a_failed_call_whose_settle_row_cannot_be_written_says_so() {
    // ledger-fail-failrow: the connector's failure is not what the turn reports when her own trace cannot keep it.
    let rig = Rig::new();
    rig.ledger.refuses.borrow_mut().push("settle");
    let cut = Failed { reason: "the provider failed the call: RateLimited".into(), outage: true, usage: Some(usage(1000, 0, 0, 0)) };
    let turn = rig.run(&Script::new(vec![Err(cut.clone())]), "x");
    assert!(matches!(&turn.ended, Ended::Failed(failed) if failed.reason.contains("could not be written") && failed != &cut), "{:?}", turn.ended);
    assert!(near(turn.usd, 0.002));
    assert!(near(day_of(&rig), rig.bounds.wake_usd), "unsettled, so at the worst case");
}

#[test]
fn t_a1_a_failed_call_with_no_usage_is_charged_the_worst_case() {
    let rig = Rig::new();
    let outage = Failed { reason: "the connector did not answer".into(), outage: true, usage: None };
    let turn = rig.run(&Script::new(vec![Err(outage.clone())]), "x");
    assert_eq!(turn.ended, Ended::Failed(outage), "the connector's own failure, outage flag intact");
    assert!(near(turn.usd, rig.bounds.wake_usd), "{}", turn.usd);
    assert!(near(day_of(&rig), rig.bounds.wake_usd), "and the day carries it: {}", day_of(&rig));
    // A failure that did report usage is charged what it used.
    let rig = Rig::new();
    rig.run(&Script::new(vec![Err(Failed { reason: "cut".into(), outage: false, usage: Some(usage(1000, 0, 0, 0)) })]), "x");
    assert!(near(day_of(&rig), 0.002), "{}", day_of(&rig));
}

/// L2: a call whose usage is not known is charged `agent.unmetered_usd`, not the wake's cap: with a wake cap of $1 a cut-off call stands at $0.40 of the day.
#[test]
fn t_a1_an_unmetered_call_is_charged_its_own_figure_not_the_wake_cap() {
    let mut rig = Rig::new();
    rig.bounds.wake_usd = 1.0;
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "call": "cut" })).unwrap();
    assert!(near(day_of(&rig), 0.40), "{}", day_of(&rig));
    rig.bounds.unmetered_usd = 0.25;
    assert!(near(day_of(&rig), 0.25), "the figure is tuning");
}

#[test]
fn t_a1_a_call_that_was_never_settled_stands_at_the_worst_case() {
    // A start killed between the call row and its answer leaves a call row alone.
    let rig = Rig::new();
    for at in 0..7 {
        rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "call": format!("seed{at}") })).unwrap();
    }
    assert!(near(day_of(&rig), 7.0 * 0.40));
    let turn = rig.run(&Script::new(vec![ends("Fine.", small())]), "x");
    assert_eq!(turn.ended, Ended::EndTurn, "$2.80 is under the day's $3");
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "call": "seed9" })).unwrap();
    let model = Script::new(vec![]);
    assert_eq!(rig.wake(&model, "w10", "You act for her.", "y").ended, Ended::Cap(Cap::DaySpend));
    assert!(model.seen.borrow().is_empty());
    // A settle row prices its call; a usage that does not read, and a time that does not read, fail high.
    let rig = Rig::new();
    let place = rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "call": "a" })).unwrap();
    rig.ledger.append(json!({ "agent": "settle", "at": noon().to_rfc3339(), "call": "a", "reserved": place, "usage": usage(1000, 0, 0, 0) })).unwrap();
    assert!(near(day_of(&rig), 0.002));
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": "garbage" })).unwrap();
    assert!(near(day_of(&rig), 0.002 + 0.40));
    rig.ledger.append(json!({ "agent": "call", "at": "not a time", "usage": usage(1000, 0, 0, 0) })).unwrap();
    assert!(near(day_of(&rig), 0.002 + 0.40 + 0.002), "a row dated by nothing is today's");
    rig.ledger.append(json!({ "agent": "call", "at": (noon() - Duration::days(1)).to_rfc3339(), "call": "old" })).unwrap();
    assert!(near(day_of(&rig), 0.404), "yesterday's reservation is not today's");
}

// ---- The caps hold at equality, and nowhere short of it.

#[test]
fn t_a1_the_day_cap_stops_at_exactly_the_cap() {
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_500_000, 0, 0, 0) })).unwrap();
    let model = Script::new(vec![]);
    assert_eq!(rig.run(&model, "x").ended, Ended::Cap(Cap::DaySpend), "$3.00 is the cap");
    assert!(model.seen.borrow().is_empty());
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_499_999, 0, 0, 0) })).unwrap();
    assert_eq!(rig.run(&Script::new(vec![ends("Ok.", small())]), "x").ended, Ended::EndTurn);

    // Inside a wake: $2.70 behind her and a $0.30 call reaches the cap on the nose.
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_350_000, 0, 0, 0) })).unwrap();
    let model = Script::new(vec![asks("c1", "alpha", usage(0, 30_000, 0, 0))]);
    let turn = rig.run(&model, "x");
    assert_eq!(turn.ended, Ended::Cap(Cap::DaySpend));
    assert!(near(turn.receipts.last().unwrap().fields()["reached"].as_f64().unwrap(), 3.0), "the cap receipt says what the day had reached: {:?}", turn.receipts.last());
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "usage": usage(1_350_000, 0, 0, 0) })).unwrap();
    let model = Script::new(vec![asks("c1", "alpha", usage(0, 29_999, 0, 0)), ends("Ok.", small())]);
    assert_eq!(rig.run(&model, "x").ended, Ended::EndTurn, "a hair under");
}

#[test]
fn t_a1_the_wake_cap_stops_at_exactly_the_cap() {
    let rig = Rig::new();
    let model = Script::new(vec![asks("c1", "alpha", usage(0, 40_000, 0, 0))]);
    let turn = rig.run(&model, "x");
    assert_eq!((turn.ended, turn.model_calls), (Ended::Cap(Cap::WakeSpend), 1), "$0.40 is the cap");
    let rig = Rig::new();
    let model = Script::new(vec![asks("c1", "alpha", usage(0, 39_999, 0, 0)), ends("Ok.", small())]);
    let turn = rig.run(&model, "x");
    assert_eq!((turn.ended, turn.model_calls), (Ended::EndTurn, 2));
}

// ---- Prices.

#[test]
fn t_a1_every_priced_term_is_the_pages() {
    let mut bounds = AgentTuning::default();
    let million = 1_000_000;
    // Claude Sonnet 5.5, platform.claude.com pricing, 2026-11-29.
    assert!(near(price(&bounds, &usage(million, 0, 0, 0)), 2.0));
    assert!(near(price(&bounds, &usage(0, million, 0, 0)), 10.0));
    assert!(near(price(&bounds, &usage(0, 0, million, 0)), 0.10), "a cache hit is 0.05x input");
    assert!(near(price(&bounds, &usage(0, 0, 0, million)), 4.0), "Long writes the one-hour cache");
    bounds.retention = CacheRetention::Short;
    assert!(near(price(&bounds, &usage(0, 0, 0, million)), 2.50), "Short writes the five-minute cache");
    // A model the table does not list is priced at the dearest of each term.
    let other = Spent { model: "claude-unlisted".into(), ..usage(0, 0, 0, million) };
    assert!(near(price(&bounds, &other), 2.50));
}

// ---- The session's freshness, pinned at its edges.

#[test]
fn t_a1_a_changed_model_or_tool_discards() {
    let mut rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", small())]), "one");
    rig.bounds.model = "claude-other".into();
    let model = Script::new(vec![ends("Second.", small())]);
    rig.wake(&model, "w2", "You act for her.", "two");
    assert_eq!((model.seen.borrow()[0].len(), rig.discards()), (1, vec!["digest".to_owned()]));

    for change in ["parameters", "description"] {
        let rig = Rig::new();
        rig.run(&Script::new(vec![ends("First.", small())]), "one");
        if change == "parameters" {
            rig.stub.parameters.replace("{\"type\":\"object\",\"properties\":{\"room\":{\"type\":\"string\"}}}".into());
        } else {
            rig.stub.description.replace("stub, changed".into());
        }
        let model = Script::new(vec![ends("Second.", small())]);
        rig.wake(&model, "w2", "You act for her.", "two");
        assert_eq!((model.seen.borrow()[0].len(), rig.discards()), (1, vec!["digest".to_owned()]), "{change}");
    }
    // Nothing changed: kept.
    let rig = Rig::new();
    rig.run(&Script::new(vec![ends("First.", small())]), "one");
    let model = Script::new(vec![ends("Second.", small())]);
    rig.wake(&model, "w2", "You act for her.", "two");
    assert_eq!(model.seen.borrow()[0].len(), 3);
}

#[test]
fn t_a1_a_miss_inside_a_wake_is_judged_on_the_prefix_the_wake_itself_sent() {
    // A fresh session: nothing was warm at the start. The first call writes a 3,100 token prefix; the second, which
    // should read it, reads nothing. The cold judgement needs the prefix the wake's own first call left.
    let rig = Rig::new();
    let model = Script::new(vec![asks("c1", "alpha", usage(100, 5, 0, 3000)), ends("Done.", usage(3200, 5, 0, 0))]);
    let turn = rig.run(&model, "x");
    assert_eq!(turn.ended, Ended::EndTurn);
    assert_eq!(rig.discards(), ["cache_miss"]);
    assert!(rig.session.load().unwrap().is_none());
}

#[test]
fn t_a1_the_cache_minimum_is_inclusive() {
    for (prefix, cold) in [(2048, true), (2047, false)] {
        let rig = Rig::new();
        rig.run(&Script::new(vec![ends("First.", usage(prefix - 1000, 5, 0, 1000))]), "one");
        rig.wake(&Script::new(vec![ends("Second.", usage(prefix + 10, 5, 0, 0))]), "w2", "You act for her.", "two");
        assert_eq!(rig.discards() == ["cache_miss"], cold, "a prefix of {prefix}");
    }
}

#[test]
fn t_a1_a_session_lives_to_its_ttl_less_the_margin_and_not_a_second_past() {
    for (retention, life) in [(CacheRetention::Long, 3540), (CacheRetention::Short, 240)] {
        let mut rig = Rig::new();
        rig.bounds.retention = retention;
        rig.run(&Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]), "one");
        rig.clock.set(noon() + Duration::seconds(life));
        let model = Script::new(vec![ends("Second.", usage(100, 5, 4900, 0))]);
        rig.wake(&model, "w2", "You act for her.", "two");
        assert!(rig.discards().is_empty() && model.seen.borrow()[0].len() == 3, "{retention:?} at {life} s is kept");
        // The wake just made renewed it: one second past that life it goes.
        rig.clock.set(noon() + Duration::seconds(2 * life + 1));
        let model = Script::new(vec![ends("Third.", usage(5000, 5, 0, 0))]);
        rig.wake(&model, "w3", "You act for her.", "three");
        assert_eq!((rig.discards(), model.seen.borrow()[0].len()), (vec!["ttl".to_owned()], 1), "{retention:?} one second past");
    }
}

#[test]
fn t_a1_a_prompt_is_kept_to_the_session_ceiling_and_not_a_token_past() {
    for (written, kept) in [(100, true), (101, false)] {
        let mut rig = Rig::new();
        rig.bounds.max_session_tokens = 1000;
        rig.run(&Script::new(vec![ends("First.", usage(900, 5, 0, written))]), "one");
        rig.wake(&Script::new(vec![ends("Second.", small())]), "w2", "You act for her.", "two");
        assert_eq!(rig.discards().is_empty(), kept, "a prompt of {}", 900 + written);
    }
}

#[test]
fn t_a1_a_session_keeps_its_birth_and_a_new_one_takes_the_time_of_its_first_call() {
    let rig = Rig::new();
    let first = Script::new(vec![ends("First.", usage(100, 5, 0, 4900))]);
    rig.run(&first, "one");
    let born = rig.session.load().unwrap().unwrap();
    assert_eq!((born.created_at, born.last_call_at), (noon(), noon()));
    rig.clock.set(noon() + Duration::minutes(10));
    let second = Script::new(vec![ends("Second.", usage(100, 5, 4900, 0))]);
    rig.wake(&second, "w2", "You act for her.", "two");
    let kept = rig.session.load().unwrap().unwrap();
    assert_eq!((kept.created_at, kept.last_call_at), (noon(), noon() + Duration::minutes(10)), "birth stays, the last call moves");
    assert_eq!(first.conversations.borrow()[0], second.conversations.borrow()[0], "one conversation while the session lives");
    // Discarded and begun again: it is born at the new time, and the conversation is a new one.
    rig.clock.set(noon() + Duration::hours(3));
    let third = Script::new(vec![ends("Third.", small())]);
    rig.wake(&third, "w3", "You act for her.", "three");
    let reborn = rig.session.load().unwrap().unwrap();
    assert_eq!((reborn.created_at, reborn.last_call_at), (noon() + Duration::hours(3), noon() + Duration::hours(3)));
    assert_ne!(first.conversations.borrow()[0], third.conversations.borrow()[0]);
}

#[test]
fn a_session_store_that_cannot_be_forgotten_is_an_error_and_one_already_gone_is_not() {
    let dir = tempfile::tempdir().unwrap();
    // Nothing to forget: no store, and not even a directory to hold one.
    assert!(FileSession::new(dir.path().join("none").join("agent-session.cc")).discard().is_ok());
    assert!(FileSession::new(dir.path().join("agent-session.cc")).discard().is_ok());
    // A store that cannot be opened is removed whole; one that cannot be removed is a fault, not a quiet success.
    let blocked = dir.path().join("blocked.cc");
    std::fs::create_dir(&blocked).unwrap();
    assert!(FileSession::new(&blocked).discard().is_err());
}

#[test]
fn t_a1_a_retried_wake_does_not_settle_the_orphan_it_reuses_the_name_of() {
    // A start killed after its call row left `w1-m1` with no settle row. The retry runs under the same wake id and so asks
    // for `w1-m1` again; its settle row is the retry's, and the orphan stays at the wake cap.
    let rig = Rig::new();
    rig.ledger.append(json!({ "agent": "call", "at": noon().to_rfc3339(), "wake": "w1", "call": "w1-m1", "model": MODEL })).unwrap();
    let turn = rig.run(&Script::new(vec![ends("Ok.", small())]), "x");
    assert_eq!(turn.ended, Ended::EndTurn);
    assert!(near(day_of(&rig), 0.40 + 0.0004), "{}", day_of(&rig));
    // And the other way about: the retry's own call row is not priced by a settle that names an earlier place.
    let rows = rig.ledger.rows.borrow();
    let settle = rows.iter().find(|row| row["agent"] == "settle").unwrap();
    assert_eq!(settle["reserved"], 1, "the retry's call row, not the orphan at place 0");
}

#[test]
fn t_a1_a_call_that_reports_no_token_is_charged_the_worst_case() {
    let rig = Rig::new();
    let turn = rig.run(&Script::new(vec![ends("Ok.", usage(0, 0, 0, 0))]), "x");
    assert_eq!(turn.ended, Ended::EndTurn);
    assert!(near(turn.usd, rig.bounds.wake_usd) && near(day_of(&rig), rig.bounds.wake_usd), "{} {}", turn.usd, day_of(&rig));
    // A failed call that reports a usage of nothing.
    let rig = Rig::new();
    let nothing = Failed { reason: "cut".into(), outage: true, usage: Some(usage(0, 0, 0, 0)) };
    let turn = rig.run(&Script::new(vec![Err(nothing.clone())]), "x");
    assert_eq!(turn.ended, Ended::Failed(nothing));
    assert!(near(turn.usd, rig.bounds.wake_usd) && near(day_of(&rig), rig.bounds.wake_usd), "{} {}", turn.usd, day_of(&rig));
    // One token of anything is a count: it is priced.
    for one in [usage(1, 0, 0, 0), usage(0, 1, 0, 0), usage(0, 0, 1, 0), usage(0, 0, 0, 1)] {
        let rig = Rig::new();
        rig.run(&Script::new(vec![ends("Ok.", one)]), "x");
        assert!(day_of(&rig) < 1e-4, "{}", day_of(&rig));
    }
}

// ---------------------------------------------------------------------------------------------
// A2: the tools and the fresh seed.

/// A fresh session's first user text holds her ready intentions; one that is not ready, or has expired, is not listed. A kept
/// session's next text is the wake's input alone.
#[test]
fn t_a2_fresh_seed_ready_intentions() {
    let intention = |summary: &str, readiness: &str, expires: DateTime<Utc>| json!({ "customActionType": "intention", "status": "active", "readiness": readiness, "summary": summary, "expiresAt": expires.to_rfc3339() });
    let state = json!({ "candidateActions": { "actions": [
        intention("finish the map of the commons", "ready", noon() + Duration::days(2)),
        intention("ask Kiko about the release", "ready", noon() - Duration::hours(1)),
        intention("write to the operator", "later", noon() + Duration::days(2)),
    ] } });
    let fresh = ready_intentions(&state, noon());
    let rig = Rig::new();
    let model = Script::new(vec![ends("Ok.", small()), ends("Ok.", small())]);
    let clock = || rig.clock.get();
    let executors: [&dyn Executor; 1] = [&rig.stub];
    let agent = Agent { model: &model, session: &rig.session, executors: &executors, ledger: &rig.ledger, bounds: &rig.bounds, clock: &clock };
    step(&agent, &Wake { id: "w1", wake: "w1", opening: "", first: true, instructions: "i", input: "She wakes.", fresh: &fresh }).unwrap();
    let first = match &model.seen.borrow()[0][0] {
        InputItem::UserText { text } => text.clone(),
        other => panic!("{other:?}"),
    };
    assert!(first.contains("finish the map of the commons") && first.ends_with("She wakes."), "{first}");
    assert!(!first.contains("ask Kiko") && !first.contains("write to the operator"), "an expired or unready intention is not listed: {first}");
    step(&agent, &Wake { id: "w2", wake: "w2", opening: "", first: true, instructions: "i", input: "Again.", fresh: &fresh }).unwrap();
    let kept = model.seen.borrow()[1].clone();
    assert!(matches!(kept.last(), Some(InputItem::UserText { text }) if text == "Again."), "a kept session is not seeded again: {kept:?}");
    assert_eq!(ready_intentions(&json!({}), noon()), "");
}

/// A forge that answers 404 is a read with status `error` and the failure's words, never `ok` with nothing in it.
#[test]
fn t_a2_read_error_status() {
    struct Forge404;
    impl crate::projection::domain::ForgeGet for Forge404 {
        fn get(&self, _: &str) -> Result<(u16, String)> {
            Ok((404, String::new()))
        }
    }
    struct OnTheForge;
    impl crate::projection::read::ReadSource for OnTheForge {
        fn read(&self, request: &crate::projection::read::ReadRequest, _: DateTime<Utc>) -> std::result::Result<String, crate::projection::read::ReadFailure> {
            match request {
                crate::projection::read::ReadRequest::Repo(target) => crate::projection::read::repo_read(&Forge404, target),
                _ => Err(crate::projection::read::ReadFailure::Failed),
            }
        }
    }
    let tool = read::Read { source: Some(&OnTheForge), since: noon() };
    let call = |arguments: Value| ToolCall { call_id: "c".into(), name: "read".into(), arguments: arguments.to_string() };
    let receipt = tool.run(&call(json!({ "kind": "repo", "target": "GameCult/Huginn/missing.md" })));
    assert_eq!(receipt.status(), Status::Error);
    assert_eq!((&receipt.fields()["failure"], &receipt.fields()["why"]), (&json!("not_found"), &json!("it is not there")));
    assert!(receipt.fields().get("text").is_none());
    let refused = tool.run(&call(json!({ "kind": "ftp", "target": "x" })));
    assert_eq!(refused.status(), Status::Refused);
    assert_eq!(tool.run(&call(json!({ "target": "x" }))).status(), Status::Refused, "arguments that do not fit are refused, never guessed at");
}

#[test]
fn request_tool_is_a_receipt_and_nothing_else() {
    let call = ToolCall { call_id: "c".into(), name: "request_tool".into(), arguments: json!({ "what": "a calendar", "why": "to keep the date" }).to_string() };
    let receipt = request_tool::RequestTool.run(&call);
    assert_eq!((receipt.status(), &receipt.fields()["what"]), (Status::Ok, &json!("a calendar")));
}

/// The shell writes one request to her box's socket and returns the box's receipt; a socket that closes without an answer, or
/// none at all, is status `error`.
#[cfg(unix)]
#[test]
fn t_a2_shell_via_box_socket() {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("box.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let door = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for answer in [Some(json!({ "tool": "shell", "status": "ok", "exit": 0, "duration_ms": 4, "stdout_tail": "hi
", "stderr_tail": "", "wrote": [] })), None] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            stream.read_to_string(&mut request).unwrap();
            requests.push(serde_json::from_str::<Value>(&request).unwrap());
            if let Some(answer) = answer {
                stream.write_all(answer.to_string().as_bytes()).unwrap();
            }
        }
        requests
    });
    let shell = shell::Shell { socket: socket.clone() };
    let call = ToolCall { call_id: "c".into(), name: "shell".into(), arguments: json!({ "command": "echo hi", "timeout_s": 500 }).to_string() };
    let receipt = shell.run(&call);
    assert_eq!((receipt.status(), &receipt.fields()["stdout_tail"], &receipt.fields()["exit"]), (Status::Ok, &json!("hi
"), &json!(0)), "the box's receipt, passed through");
    let closed = shell.run(&call);
    assert_eq!(closed.status(), Status::Error, "{closed:?}");
    let requests = door.join().unwrap();
    assert_eq!(requests[0], json!({ "command": "echo hi", "timeout_s": 120 }), "one request, its timeout held to the most a command may run");
    let gone = shell::Shell { socket: dir.path().join("nobody.sock") }.run(&call);
    assert_eq!((gone.status(), &gone.fields()["why"]), (Status::Error, &json!("the box could not be reached")));
}

/// The shell's receipt names the command it answers, answered or not, and holds no more of it than an output stream's tail: a
/// longer command is clipped to `TAIL_BYTES`.
#[test]
fn the_shell_receipt_names_its_command_within_the_tail_bound() {
    let dir = tempfile::tempdir().unwrap();
    let shell = shell::Shell { socket: dir.path().join("nobody.sock") };
    let run = |command: &str| shell.run(&ToolCall { call_id: "c".into(), name: "shell".into(), arguments: json!({ "command": command }).to_string() });
    assert_eq!(run("ls /srv/commons").fields()["command"], json!("ls /srv/commons"));
    let long = format!("echo {}", "x".repeat(2 * crate::sandbox::TAIL_BYTES));
    let named = run(&long).fields()["command"].as_str().unwrap().to_owned();
    assert!(named.len() <= crate::sandbox::TAIL_BYTES && named.starts_with("echo xxx") && named.ends_with('…'), "{}", named.len());
}

// ---- A wake of several turns: ids, opening and spend.

impl Rig {
    /// Turn `id` of wake `wake`, given `opening` when `first` or when the session starts fresh.
    fn turn(&self, model: &Script, wake: &str, id: &str, opening: &str, input: &str, first: bool) -> Turn {
        let clock = || self.clock.get();
        let executors: [&dyn Executor; 1] = [&self.stub];
        let agent = Agent { model, session: &self.session, executors: &executors, ledger: &self.ledger, bounds: &self.bounds, clock: &clock };
        step(&agent, &Wake { id, wake, opening, instructions: "You act for her.", input, fresh: "", first }).unwrap()
    }
}

/// W1-I3: two turns of one wake never share a request id: the connector would read the repeat as a replay of the first.
#[test]
fn t_w1_no_two_calls_of_one_wake_share_a_request_id() {
    let rig = Rig::new();
    let model = Script::new(vec![asks("c1", "alpha", small()), ends("One.", small()), ends("Two.", small())]);
    rig.turn(&model, "n3-9", "n3-9-t1", "OPEN\n", "first line", true);
    rig.turn(&model, "n3-9", "n3-9-t2", "OPEN\n", "second line", false);
    let ids = model.ids.borrow().clone();
    assert_eq!(ids, ["n3-9-t1-m1", "n3-9-t1-m2", "n3-9-t2-m1"]);
    let calls: Vec<String> = rig.ledger.kinds("call").iter().map(|row| row["call"].as_str().unwrap().to_owned()).collect();
    assert_eq!(calls, ids, "and the rows of her trace name the same calls");
}

/// W1-I4: the opening is given on the wake's first turn, not again to a session that kept it, and again to a session discarded mid-wake:
/// it is never reseeded with the bare lines.
#[test]
fn t_w1_a_session_discarded_mid_wake_is_reseeded_with_the_opening() {
    let rig = Rig::new();
    // The first turn's prompt is past what a session keeps, so the second turn finds it too long and discards it.
    let model = Script::new(vec![ends("One.", usage(90_000, 5, 0, 0)), ends("Two.", small())]);
    rig.turn(&model, "n3-9", "n3-9-t1", "OPEN: the narration\n", "first line", true);
    rig.turn(&model, "n3-9", "n3-9-t2", "OPEN: the narration\n", "second line", false);
    assert_eq!(rig.discards(), ["too_long"]);
    assert_eq!(model.seen.borrow()[0], [InputItem::UserText { text: "OPEN: the narration\nfirst line".into() }]);
    assert_eq!(model.seen.borrow()[1], [InputItem::UserText { text: "OPEN: the narration\nsecond line".into() }], "the new session starts with the wake's opening, then the new lines");

    // A session that is kept carries the opening already: the next turn's input is its lines alone.
    let rig = Rig::new();
    let model = Script::new(vec![ends("One.", small()), ends("Two.", small())]);
    rig.turn(&model, "n3-9", "n3-9-t1", "OPEN: the narration\n", "first line", true);
    rig.turn(&model, "n3-9", "n3-9-t2", "OPEN: the narration\n", "second line", false);
    assert!(rig.discards().is_empty());
    assert_eq!(model.seen.borrow()[1].last(), Some(&InputItem::UserText { text: "second line".into() }));
    assert_eq!(model.seen.borrow()[1].len(), 3, "the turn's lines follow the first turn's items");
}

/// W1: the wake's spend is summed across its turns: a second turn is stopped by what the first spent, though it has spent little itself.
#[test]
fn t_w1_the_wake_spend_cap_counts_every_turn_of_the_wake() {
    let rig = Rig::new();
    // 30k output tokens at $10 a million is $0.30 of the wake's $0.40.
    let first = rig.turn(&Script::new(vec![ends("One.", usage(10, 30_000, 0, 0))]), "n3-9", "n3-9-t1", "OPEN\n", "first line", true);
    assert!(first.usd > 0.25 && first.usd < 0.40, "{}", first.usd);
    // The second turn's first call costs $0.15, which is under the cap on its own and over it with the first turn's $0.30.
    let model = Script::new(vec![asks("c2", "alpha", usage(10, 15_000, 0, 0))]);
    let second = rig.turn(&model, "n3-9", "n3-9-t2", "OPEN\n", "second line", false);
    assert_eq!((second.ended, second.model_calls), (Ended::Cap(Cap::WakeSpend), 1), "no second call is made");
    assert!(second.usd < 0.40, "the turn alone spent {}", second.usd);

    // Another wake's turns are not this wake's.
    let other = rig.turn(&Script::new(vec![ends("Fresh.", small())]), "n4-9", "n4-9-t1", "OPEN\n", "a line", true);
    assert_eq!(other.ended, Ended::EndTurn);
}
