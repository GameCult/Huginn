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
}

impl Script {
    fn new(answers: Vec<std::result::Result<Stepped, Failed>>) -> Self {
        Self { answers: RefCell::new(answers.into()), seen: RefCell::default(), ids: RefCell::default() }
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
        assert!(!request.tools.is_empty() && request.retention.is_some(), "the loop always sends its tools and asks for the cache");
        self.answers.borrow_mut().pop_front().expect("the loop called the model past the script")
    }
}

/// Two stub tools; each call is answered `ok` with the arguments echoed.
struct Stub {
    ran: RefCell<Vec<String>>,
}

impl Stub {
    fn new() -> Self {
        Self { ran: RefCell::default() }
    }
}

impl Executor for Stub {
    fn definitions(&self) -> Vec<ToolDefinition> {
        ["alpha", "beta"].map(|name| ToolDefinition { name: name.into(), description: format!("the {name} stub"), parameters_json: "{\"type\":\"object\"}".into() }).to_vec()
    }

    fn run(&self, call: &ToolCall) -> Receipt {
        self.ran.borrow_mut().push(call.name.clone());
        Receipt::new(&call.name, Status::Ok, json!({ "arguments": call.arguments }))
    }
}

#[derive(Default)]
struct Memory {
    rows: RefCell<Vec<Value>>,
}

impl Ledger for Memory {
    fn rows(&self) -> Result<Vec<Value>> {
        Ok(self.rows.borrow().clone())
    }

    fn append(&self, row: Value) -> Result<()> {
        self.rows.borrow_mut().push(row);
        Ok(())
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
        Self { dir, session, ledger: Memory::default(), stub: Stub::new(), clock: Cell::new(noon()), bounds: AgentTuning::default() }
    }

    fn wake(&self, model: &Script, id: &str, instructions: &str, input: &str) -> Turn {
        let clock = || self.clock.get();
        let executors: [&dyn Executor; 1] = [&self.stub];
        let agent = Agent { model, session: &self.session, executors: &executors, ledger: &self.ledger, bounds: &self.bounds, clock: &clock };
        step(&agent, &Wake { id, instructions, input }).unwrap()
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
    assert_eq!(rig.ledger.kinds("call").len(), 3);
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
    let (bounds, stub) = (AgentTuning::default(), Stub::new());
    let clock = noon;
    let executors: [&dyn Executor; 1] = [&stub];
    // One expensive wake: 400k output tokens at $10 a million is $4.00.
    {
        let ledger = TraceLedger::new(&trace, "w1");
        let agent = Agent { model: &Script::new(vec![ends("Long.", usage(10, 400_000, 0, 0))]), session: &session, executors: &executors, ledger: &ledger, bounds: &bounds, clock: &clock };
        assert_eq!(step(&agent, &Wake { id: "w1", instructions: "i", input: "x" }).unwrap().ended, Ended::EndTurn);
    }
    // A restart: nothing of the first run is held but her trace and the session file.
    let trace = FileTrace::new(dir.path().join("trace.cc"));
    let ledger = TraceLedger::new(&trace, "w2");
    let model = Script::new(vec![]);
    let agent = Agent { model: &model, session: &session, executors: &executors, ledger: &ledger, bounds: &bounds, clock: &clock };
    let turn = step(&agent, &Wake { id: "w2", instructions: "i", input: "y" }).unwrap();
    assert_eq!(turn.ended, Ended::Cap(Cap::DaySpend));
    assert!(model.seen.borrow().is_empty());
    // Her trace holds the call and the cap as agent rows, and `is_real` reads neither as a turn.
    let records = trace.records().unwrap();
    assert!(records.len() == 2 && records.iter().all(|record| record.get("agent").is_some() && !crate::projection::turn::is_real(record)), "{records:?}");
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
    let calls = rig.ledger.kinds("call");
    assert_eq!((calls.len(), calls[0]["failed"].as_str()), (1, Some("the provider failed the call: RateLimited")));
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
    assert!(step(&agent, &Wake { id: "w", instructions: "i", input: "x" }).is_err());
    assert!(step(&Agent { executors: &[&first], ..agent }, &Wake { id: "w", instructions: "i", input: " " }).is_err());
}

#[test]
fn her_agent_is_named_and_carries_no_persona_of_its_own() {
    let text = instructions("Eureka");
    assert!(text.starts_with("You act for Eureka.") && text.contains("her own words where her prose gave them"));
}
