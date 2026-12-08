use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use cultnet_rs::Selection;
use eureka_pipeline::{
    PipelineDocument, PipelineHeader, PipelineId, PipelineKind, PipelineProvenance, PipelineRef,
    PipelineScope, PipelineStatus, Short, Slug,
};
use huginn_mind::{
    Faculty, PipelineAdmissionOutcome, PipelineFacts, PipelineHeaderView, PipelinePageItems,
    PipelineSelectionPage,
};

use super::*;
use crate::chat_client::{
    Basis, ChatDelivery, ChatFetchReceipt, ChatFetchRequest, ChatOpenDirectReceipt,
    ChatOpenDirectRequest, ChatPending, ChatRead, ChatSendReceipt, ChatSendRequest, Form,
    ReplyLink, TailLine,
};
use crate::chat_gate::{Config as GateConfig, Request as GateRequest, bind_gate, call_socket, serve_bound};
use crate::control::{ControlWriter, SwarmWriter, control_path, swarm_path, with_root};

struct MockChat {
    pending_replies: RefCell<VecDeque<Result<ChatPending>>>,
    send_replies: RefCell<VecDeque<Result<ChatSendReceipt>>>,
    acks: RefCell<Vec<u64>>,
    on_ack: RefCell<Option<Box<dyn FnMut(u64)>>>,
}

impl MockChat {
    fn new() -> Self {
        Self {
            pending_replies: RefCell::new(VecDeque::new()),
            send_replies: RefCell::new(VecDeque::new()),
            acks: RefCell::new(Vec::new()),
            on_ack: RefCell::new(None),
        }
    }

    fn push_pending(&self, pending: ChatPending) {
        self.pending_replies.borrow_mut().push_back(Ok(pending));
    }
}

impl Chat for MockChat {
    fn pending(&self, _after_seq: u64) -> Result<ChatPending> {
        match self.pending_replies.borrow_mut().pop_front() {
            Some(reply) => reply,
            None => Ok(ChatPending {
                persona: "nibu".into(),
                deliveries: vec![],
                tail: None,
                tail_gaps: vec![],
            }),
        }
    }

    fn send(&self, _request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        self.send_replies
            .borrow_mut()
            .pop_front()
            .expect("queued send reply")
    }

    fn open_direct(&self, _request: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
        bail!("unused")
    }

    fn fetch(&self, _request: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
        bail!("unused")
    }

    fn ack(&self, through_seq: u64) -> Result<()> {
        self.acks.borrow_mut().push(through_seq);
        if let Some(cb) = self.on_ack.borrow_mut().as_mut() {
            cb(through_seq);
        }
        Ok(())
    }

    fn read(&self, _read: &ChatRead) -> Result<()> {
        Ok(())
    }
}

struct FakeBrake {
    result: Cell<std::result::Result<(), HeldReason>>,
}

impl FakeBrake {
    fn released() -> Self {
        Self {
            result: Cell::new(Ok(())),
        }
    }
}

impl BrakeCheck for FakeBrake {
    fn check(&self, _instance: &Slug) -> std::result::Result<(), HeldReason> {
        self.result.get()
    }
}

struct FakeSeed {
    text: String,
    calls: Cell<usize>,
}

impl FakeSeed {
    fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            calls: Cell::new(0),
        }
    }
}

impl SeedSource for FakeSeed {
    fn seed(&self, _instance: &Slug) -> Result<String> {
        self.calls.set(self.calls.get() + 1);
        Ok(self.text.clone())
    }
}

struct FakeClock {
    now: Cell<DateTime<Utc>>,
    sleeps: Cell<usize>,
    on_sleep: RefCell<Option<Box<dyn FnMut(usize)>>>,
}

impl FakeClock {
    fn at(unix_s: i64) -> Self {
        Self {
            now: Cell::new(Utc.timestamp_opt(unix_s, 0).unwrap()),
            sleeps: Cell::new(0),
            on_sleep: RefCell::new(None),
        }
    }

    fn advance_secs(&self, secs: i64) {
        self.now.set(self.now.get() + ChronoDuration::seconds(secs));
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        self.now.get()
    }

    fn sleep(&self, duration: Duration) {
        let count = self.sleeps.get() + 1;
        self.sleeps.set(count);
        self.now.set(
            self.now.get() + ChronoDuration::milliseconds(i64::try_from(duration.as_millis()).unwrap_or(0)),
        );
        if let Some(cb) = self.on_sleep.borrow_mut().as_mut() {
            cb(count);
        }
    }
}

struct ScriptedTurn {
    lines: Vec<ChildRead>,
    on_write: Option<Box<dyn FnMut(&str)>>,
}

struct ScriptedChild {
    turns: VecDeque<ScriptedTurn>,
    current: VecDeque<ChildRead>,
    writes: Arc<Mutex<Vec<String>>>,
    closed: Arc<Mutex<bool>>,
    stops: Arc<Mutex<Vec<ChildStop>>>,
    eof_on_close: bool,
}

impl AgyChild for ScriptedChild {
    fn write_line(&mut self, line: &str) -> Result<()> {
        self.writes.lock().unwrap().push(line.to_string());
        if let Some(mut turn) = self.turns.pop_front() {
            if let Some(mut cb) = turn.on_write.take() {
                cb(line);
            }
            self.current.extend(turn.lines);
        }
        Ok(())
    }

    fn close_input(&mut self) {
        *self.closed.lock().unwrap() = true;
        if self.eof_on_close {
            self.current.push_back(ChildRead::Eof);
        }
    }

    fn next(&mut self, _timeout: Duration) -> ChildRead {
        self.current.pop_front().unwrap_or(ChildRead::Timeout)
    }

    fn stop(&mut self, how: ChildStop) -> bool {
        self.stops.lock().unwrap().push(how);
        self.current.push_back(ChildRead::Exited(Some(0)));
        true
    }
}

struct ScriptedSpawner {
    spawns: RefCell<VecDeque<ScriptedChild>>,
    specs: RefCell<Vec<SandboxSpec>>,
    spawn_errors: RefCell<VecDeque<anyhow::Error>>,
}

impl ScriptedSpawner {
    fn new() -> Self {
        Self {
            spawns: RefCell::new(VecDeque::new()),
            specs: RefCell::new(Vec::new()),
            spawn_errors: RefCell::new(VecDeque::new()),
        }
    }

    fn push_child(&self, child: ScriptedChild) {
        self.spawns.borrow_mut().push_back(child);
    }
}

impl AgySpawner for ScriptedSpawner {
    fn spawn(&self, spec: &SandboxSpec) -> Result<Box<dyn AgyChild>> {
        self.specs.borrow_mut().push(spec.clone());
        if let Some(err) = self.spawn_errors.borrow_mut().pop_front() {
            return Err(err);
        }
        Ok(Box::new(
            self.spawns
                .borrow_mut()
                .pop_front()
                .expect("scripted child queued"),
        ))
    }
}

struct FakeStewardMind {
    instance: Slug,
    repo: String,
    names: Vec<String>,
}

impl MindPort for FakeStewardMind {
    fn instance(&self) -> &Slug {
        &self.instance
    }

    fn query(&self, _selection: &Selection) -> Result<PipelineSelectionPage> {
        let header = PipelineHeader {
            id: PipelineId("eureka-body:stewardship:test".into()),
            kind: PipelineKind::Stewardship,
            status: PipelineStatus::InForce,
            scope: PipelineScope::Domain,
            admission: PipelineProvenance {
                faculty: Faculty::SelfFaculty,
                agent: "test".into(),
                session: "test".into(),
                tool: "test".into(),
                imported_from: None,
            },
            admitted_at: Utc::now(),
            ordinal: 1,
            facts: PipelineFacts::Stewardship {
                campaign: Short("eureka-body".into()),
                repo: eureka_pipeline::OrgRepo(self.repo.clone()),
                names: self.names.iter().map(|s| Short(s.clone())).collect(),
            },
        };
        Ok(PipelineSelectionPage {
            items: PipelinePageItems::Headers(vec![PipelineHeaderView {
                header,
                receipt: None,
                commit: None,
            }]),
            cursor: None,
        })
    }

    fn admit(&self, _agent: &str, _session: &str, _docs: Vec<PipelineDocument>) -> Result<PipelineAdmissionOutcome> {
        bail!("unused")
    }
}

fn test_config(dir: &Path) -> Config {
    Config {
        instance: Slug("nibu".into()),
        state_dir: dir.join("state"),
        socket_dir: dir.join("sock"),
        huginn_endpoint: "rudp://10.77.0.1:18878".into(),
        huginn_session: "nibu-hydrogen".into(),
        model: DEFAULT_MODEL.into(),
        oauth_file: None,
        flush_ceiling: DEFAULT_FLUSH_CEILING,
        idle_flush_s: DEFAULT_IDLE_FLUSH_S,
        daily_turn_cap: DEFAULT_DAILY_TURN_CAP,
        poll_s: 0,
        turn_timeout_s: 30,
        max_flush_failures: DEFAULT_MAX_FLUSH_FAILURES,
        agy_program: "agy".into(),
        path_env: SANDBOX_PATH.into(),
    }
}

fn gate_config(dir: &Path) -> GateConfig {
    GateConfig {
        instance: Slug("nibu".into()),
        state_dir: dir.join("state"),
        minds: vec!["@nibu:gamecult.org".into(), "@eureka:gamecult.org".into()],
        operators: vec!["@meta:gamecult.org".into()],
        own_sender: "@nibu:gamecult.org".into(),
        daily_cap: Some(50),
    }
}

fn delivery(
    seq: u64,
    room: &str,
    event_id: &str,
    sender: &str,
    at_unix_ms: u64,
    text: &str,
    basis: Option<Basis>,
) -> ChatDelivery {
    ChatDelivery {
        seq,
        room_alias: room.into(),
        room_id: format!("!{room}:gamecult.org"),
        event_id: event_id.into(),
        sender: sender.into(),
        sender_display: sender.into(),
        text: text.into(),
        at_unix_ms,
        context: vec![],
        mentions: vec![],
        is_direct: false,
        image: None,
        basis,
        form: Form::Message,
        reply_to: ReplyLink::Absent,
    }
}

#[test]
fn hydrogen_driver_bootstrap_resume_and_waking_batch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let t0_s = 1_765_000_000_i64;
    let t0_ms = (t0_s as u64) * 1000;

    // 1. Fresh start: first batch has non-waking chatter (another Mind not mentioning Nibu)
    //    followed by a waking batch. Non-waking chatter must be acked without seeding or spawning agy.
    let chat = MockChat::new();
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![delivery(
            1,
            "#swarm:gamecult.org",
            "$chatter1",
            "@eureka:gamecult.org",
            t0_ms + 1000,
            "just thinking aloud",
            None,
        )],
        tail: None,
        tail_gaps: vec![],
    });
    // Second poll: waking message in stewarded own room (#huginn) from operator,
    // first turn FAILS -> must NOT ack seq 2!
    let mut waking = delivery(
        2,
        "#huginn:gamecult.org",
        "$wake2",
        "@meta:gamecult.org",
        t0_ms + 2000,
        "status?",
        None,
    );
    waking.context.push(crate::chat_client::ContextLine {
        sender: "@eureka:gamecult.org".into(),
        text: "earlier line".into(),
        at_unix_ms: t0_ms + 1500,
    });
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![waking.clone()],
        tail: None,
        tail_gaps: vec![],
    });
    // Third poll: same waking message retries and SUCCEEDS; during this turn, client calls
    // mind-chat tail and sees $tail_already_shown.
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![waking.clone()],
        tail: None,
        tail_gaps: vec![],
    });
    // Fourth poll: $tail_already_shown arrives as a delivery -> skipped (already in handled_events) and acked!
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![delivery(
            3,
            "#huginn:gamecult.org",
            "$tail_already_shown",
            "@meta:gamecult.org",
            t0_ms + 3000,
            "already shown via tail",
            Some(Basis::Tag),
        )],
        tail: None,
        tail_gaps: vec![],
    });
    // Pre-queue tail response for the client call inside turn 2.
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![],
        tail: Some(vec![TailLine {
            room: "#huginn:gamecult.org".into(),
            event_id: "$tail_already_shown".into(),
            at_unix_ms: t0_ms + 3000,
            sender: "@meta:gamecult.org".into(),
            form: Form::Message,
            basis: Some(Basis::Tag),
            body: "already shown via tail".into(),
            reply_to: ReplyLink::Absent,
        }]),
        tail_gaps: vec![],
    });

    let engine = Arc::new(Mutex::new(
        Engine::open(gate_config(dir.path()), chat, t0_ms).unwrap(),
    ));
    let brake = FakeBrake::released();
    let seed = FakeSeed::new("SEED: Nibu persona");
    let clock = FakeClock::at(t0_s);
    let stop = AtomicBool::new(false);

    // Stop after ack 3 (the skipped $tail_already_shown).
    {
        let eng = Arc::clone(&engine);
        let stop_ref = &stop;
        // Wrap ack callback via on_ack on MockChat.
        let guard = eng.lock().unwrap();
        let _ = &guard;
    }

    let spawner = ScriptedSpawner::new();
    let writes1 = Arc::new(Mutex::new(Vec::new()));
    // Child 1: fails turn (returns ERROR) after init -> seq 2 must stay unacked, cid persisted.
    spawner.push_child(ScriptedChild {
        turns: VecDeque::from([ScriptedTurn {
            lines: vec![
                ChildRead::Line(r#"{"event":"init","conversation_id":"cid-1"}"#.into()),
                ChildRead::Line(r#"{"event":"result","status":"ERROR"}"#.into()),
            ],
            on_write: None,
        }]),
        current: VecDeque::new(),
        writes: Arc::clone(&writes1),
        closed: Arc::new(Mutex::new(false)),
        stops: Arc::new(Mutex::new(Vec::new())),
        eof_on_close: true,
    });

    // Child 2: resumes with cid-1 (no re-seed!), calls tail on Engine, returns SUCCESS.
    let writes2 = Arc::new(Mutex::new(Vec::new()));
    let eng_for_turn = Arc::clone(&engine);
    spawner.push_child(ScriptedChild {
        turns: VecDeque::from([ScriptedTurn {
            lines: vec![
                ChildRead::Line(r#"{"event":"init","conversation_id":"cid-1"}"#.into()),
                ChildRead::Line(
                    r#"{"event":"step_update","state":"DONE","step_type":"model","subagent_info":null,"usage":{"input_tokens":100,"cache_read_tokens":50,"output_tokens":20}}"#
                        .into(),
                ),
                ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into()),
            ],
            on_write: Some(Box::new(move |_| {
                let mut g = eng_for_turn.lock().unwrap();
                let ans = g
                    .handle(GateRequest::Tail { room: Some("#huginn:gamecult.org".into()) }, t0_ms + 3100)
                    .unwrap();
                assert_eq!(ans.exit, 0);
            })),
        }]),
        current: VecDeque::new(),
        writes: Arc::clone(&writes2),
        closed: Arc::new(Mutex::new(false)),
        stops: Arc::new(Mutex::new(Vec::new())),
        eof_on_close: true,
    });

    // Stop after 5 polls (covers all 4 pending batches + 1 empty poll).
    *clock.on_sleep.borrow_mut() = Some(Box::new(|count| {
        if count >= 4 {
            stop.store(true, Ordering::Release);
        }
    }));

    let mind = FakeStewardMind {
        instance: Slug("nibu".into()),
        repo: "GameCult/Huginn".into(),
        names: vec!["Huginn".into()],
    };
    let organs = Organs {
        engine: &engine,
        mind: Some(&mind),
        brake: &brake,
        seed: &seed,
        spawner: &spawner,
        clock: &clock,
    };

    let outcome = run(&cfg, &organs, &stop).unwrap();
    assert_eq!(outcome, Outcome::Stopped);

    // Seed was called ONCE (for the fresh start; the resumed retry after failure did NOT re-seed!).
    assert_eq!(seed.calls.get(), 1);
    let specs = spawner.specs.borrow();
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].conversation_id, None);
    assert_eq!(specs[1].conversation_id.as_deref(), Some("cid-1"));

    // Verify stdin JSON payload format on first bootstrap turn vs resumed turn.
    let w1: Value = serde_json::from_str(&writes1.lock().unwrap()[0]).unwrap();
    assert_eq!(w1["event"], "user");
    let c1 = w1["message"]["content"].as_str().unwrap();
    assert!(c1.contains("SEED: Nibu persona"), "{c1}");
    assert!(c1.contains("mind-chat say"), "{c1}");
    assert!(c1.contains("huginn persona memory add"), "{c1}");
    assert!(c1.contains("huginn activity"), "{c1}");
    assert!(c1.contains("huginn escalate"), "{c1}");
    assert!(c1.contains("status?"), "{c1}");

    let w2: Value = serde_json::from_str(&writes2.lock().unwrap()[0]).unwrap();
    let c2 = w2["message"]["content"].as_str().unwrap();
    assert!(!c2.contains("SEED: Nibu persona"), "resumed turn must not re-seed: {c2}");
    assert!(c2.contains("status?"), "{c2}");

    // Only seq 1 (non-waking), seq 2 (after SUCCESS), and seq 3 (already shown via tail) were acked;
    // seq 2 was NOT acked on Child 1's ERROR!
    assert_eq!(*engine.lock().unwrap().chat.acks.borrow(), vec![1, 2, 3]);

    // Persisted hydrogen-session.json holds conversation_id, context_tokens, daily_turns=1, handled_events.
    let persisted: SessionState =
        serde_json::from_str(&fs::read_to_string(cfg.state_dir.join(SESSION_FILE)).unwrap()).unwrap();
    assert_eq!(persisted.conversation_id.as_deref(), Some("cid-1"));
    assert_eq!(persisted.context_tokens, 170);
    assert_eq!(persisted.daily_turns.count, 1);
    assert!(persisted.needs_flush);
    assert!(persisted.handled_events.contains(&"$chatter1".to_string()));
    assert!(persisted.handled_events.contains(&"$wake2".to_string()));
    assert!(persisted.handled_events.contains(&"$tail_already_shown".to_string()));

    // Restarting from disk with persisted cid-1 resumes without re-seeding on a new waking message!
    let stop2 = AtomicBool::new(false);
    let clock2 = FakeClock::at(t0_s + 10);
    *clock2.on_sleep.borrow_mut() = Some(Box::new(|c| {
        if c >= 1 {
            stop2.store(true, Ordering::Release);
        }
    }));
    engine.lock().unwrap().chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![delivery(
            4,
            "#swarm:gamecult.org",
            "$wake4",
            "@meta:gamecult.org",
            t0_ms + 10_000,
            "ping nibu",
            Some(Basis::Tag),
        )],
        tail: None,
        tail_gaps: vec![],
    });
    let spawner2 = ScriptedSpawner::new();
    spawner2.push_child(ScriptedChild {
        turns: VecDeque::from([ScriptedTurn {
            lines: vec![
                ChildRead::Line(r#"{"event":"init","conversation_id":"cid-1"}"#.into()),
                ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into()),
            ],
            on_write: None,
        }]),
        current: VecDeque::new(),
        writes: Arc::new(Mutex::new(Vec::new())),
        closed: Arc::new(Mutex::new(false)),
        stops: Arc::new(Mutex::new(Vec::new())),
        eof_on_close: true,
    });
    let seed2 = FakeSeed::new("SHOULD NOT BE CALLED");
    let organs2 = Organs {
        engine: &engine,
        mind: Some(&mind),
        brake: &brake,
        seed: &seed2,
        spawner: &spawner2,
        clock: &clock2,
    };
    assert_eq!(run(&cfg, &organs2, &stop2).unwrap(), Outcome::Stopped);
    assert_eq!(seed2.calls.get(), 0);
    assert_eq!(spawner2.specs.borrow()[0].conversation_id.as_deref(), Some("cid-1"));
}

#[test]
fn hydrogen_driver_context_occupancy_and_flush_and_clear() {
    // 1. Stream-json parser rules: DONE + non-checkpoint + null subagent_info + usage object.
    assert_eq!(
        parse_stream_line(r#"{"event":"init","conversation_id":"c-99"}"#),
        StreamEvent::Init { conversation_id: "c-99".into() }
    );
    assert_eq!(
        parse_stream_line(
            r#"{"event":"step_update","state":"DONE","step_type":"model","subagent_info":null,"usage":{"input_tokens":100000,"cache_read_tokens":50000,"output_tokens":5000}}"#
        ),
        StreamEvent::StepDoneUsage { context_tokens: 155_000 }
    );
    // Excluded cases: checkpoint, subagent_info != null, state != DONE, usage == null, result.usage.
    assert_eq!(
        parse_stream_line(
            r#"{"event":"step_update","state":"DONE","step_type":"checkpoint","subagent_info":null,"usage":{"input_tokens":999,"cache_read_tokens":0,"output_tokens":1}}"#
        ),
        StreamEvent::Other
    );
    assert_eq!(
        parse_stream_line(
            r#"{"event":"step_update","state":"DONE","step_type":"model","subagent_info":{"id":"sub"},"usage":{"input_tokens":999,"cache_read_tokens":0,"output_tokens":1}}"#
        ),
        StreamEvent::Other
    );
    assert_eq!(
        parse_stream_line(
            r#"{"event":"step_update","state":"RUNNING","step_type":"model","subagent_info":null,"usage":{"input_tokens":999,"cache_read_tokens":0,"output_tokens":1}}"#
        ),
        StreamEvent::Other
    );
    assert_eq!(
        parse_stream_line(
            r#"{"event":"result","status":"SUCCESS","usage":{"input_tokens":999999,"cache_read_tokens":0,"output_tokens":1}}"#
        ),
        StreamEvent::Result {
            success: true,
            conversation_id: None,
            status: "SUCCESS".into(),
        }
    );

    // 2. Ceiling flush at 155000 -> flush prompt -> SUCCESS -> closes stdin/stops child -> clears -> reseeds on next wake.
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let t0_s = 1_765_100_000_i64;
    let t0_ms = (t0_s as u64) * 1000;

    let chat = MockChat::new();
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![delivery(
            1,
            "#swarm:gamecult.org",
            "$w1",
            "@meta:gamecult.org",
            t0_ms + 1000,
            "first wake",
            Some(Basis::Tag),
        )],
        tail: None,
        tail_gaps: vec![],
    });
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![delivery(
            2,
            "#swarm:gamecult.org",
            "$w2",
            "@meta:gamecult.org",
            t0_ms + 5000,
            "post-flush wake",
            Some(Basis::Tag),
        )],
        tail: None,
        tail_gaps: vec![],
    });

    let engine = Arc::new(Mutex::new(
        Engine::open(gate_config(dir.path()), chat, t0_ms).unwrap(),
    ));
    let brake = FakeBrake::released();
    let seed = FakeSeed::new("SEED-TEXT");
    let clock = FakeClock::at(t0_s);
    let stop = AtomicBool::new(false);

    let spawner = ScriptedSpawner::new();
    let child1_writes = Arc::new(Mutex::new(Vec::new()));
    let child1_closed = Arc::new(Mutex::new(false));
    spawner.push_child(ScriptedChild {
        turns: VecDeque::from([
            // Turn 1: hits ceiling 155_000.
            ScriptedTurn {
                lines: vec![
                    ChildRead::Line(r#"{"event":"init","conversation_id":"c-ceiling"}"#.into()),
                    ChildRead::Line(
                        r#"{"event":"step_update","state":"DONE","step_type":"model","subagent_info":null,"usage":{"input_tokens":100000,"cache_read_tokens":50000,"output_tokens":5000}}"#
                            .into(),
                    ),
                    ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into()),
                ],
                on_write: None,
            },
            // Turn 2 (on SAME live child): host flush prompt!
            ScriptedTurn {
                lines: vec![ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into())],
                on_write: None,
            },
        ]),
        current: VecDeque::new(),
        writes: Arc::clone(&child1_writes),
        closed: Arc::clone(&child1_closed),
        stops: Arc::new(Mutex::new(Vec::new())),
        eof_on_close: true,
    });
    // Child 2: fresh reseeded session after flush-and-clear!
    let child2_writes = Arc::new(Mutex::new(Vec::new()));
    spawner.push_child(ScriptedChild {
        turns: VecDeque::from([ScriptedTurn {
            lines: vec![
                ChildRead::Line(r#"{"event":"init","conversation_id":"c-reseeded"}"#.into()),
                ChildRead::Line(
                    r#"{"event":"step_update","state":"DONE","step_type":"model","subagent_info":null,"usage":{"input_tokens":2000,"cache_read_tokens":0,"output_tokens":500}}"#
                        .into(),
                ),
                ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into()),
            ],
            on_write: None,
        }]),
        current: VecDeque::new(),
        writes: Arc::clone(&child2_writes),
        closed: Arc::new(Mutex::new(false)),
        stops: Arc::new(Mutex::new(Vec::new())),
        eof_on_close: true,
    });

    *clock.on_sleep.borrow_mut() = Some(Box::new(|c| {
        if c >= 1 {
            stop.store(true, Ordering::Release);
        }
    }));

    let organs = Organs {
        engine: &engine,
        mind: None,
        brake: &brake,
        seed: &seed,
        spawner: &spawner,
        clock: &clock,
    };
    assert_eq!(run(&cfg, &organs, &stop).unwrap(), Outcome::Stopped);
    assert_eq!(seed.calls.get(), 2, "must seed initially and reseed after flush-and-clear");
    assert!(*child1_closed.lock().unwrap(), "child1 stdin must be closed on flush");
    assert_eq!(child1_writes.lock().unwrap().len(), 2);
    assert!(child1_writes.lock().unwrap()[1].contains("huginn persona"));
    assert_eq!(spawner.specs.borrow()[1].conversation_id, None);
    assert!(child2_writes.lock().unwrap()[0].contains("SEED-TEXT"));

    // 3. Idle flush after 86400s when needs_flush == true, and bounded flush failures force-clear.
    let stop3 = AtomicBool::new(false);
    let clock3 = FakeClock::at(t0_s + 86_500);
    let spawner3 = ScriptedSpawner::new();
    // 2 failed flush attempts, then 3rd fails -> force-clears at MAX_FLUSH_FAILURES (3).
    for _ in 0..3 {
        spawner3.push_child(ScriptedChild {
            turns: VecDeque::from([ScriptedTurn {
                lines: vec![ChildRead::Line(r#"{"event":"result","status":"ERROR"}"#.into())],
                on_write: None,
            }]),
            current: VecDeque::new(),
            writes: Arc::new(Mutex::new(Vec::new())),
            closed: Arc::new(Mutex::new(false)),
            stops: Arc::new(Mutex::new(Vec::new())),
            eof_on_close: true,
        });
    }
    *clock3.on_sleep.borrow_mut() = Some(Box::new(|c| {
        if c >= 3 {
            stop3.store(true, Ordering::Release);
        }
    }));
    let organs3 = Organs {
        engine: &engine,
        mind: None,
        brake: &brake,
        seed: &seed,
        spawner: &spawner3,
        clock: &clock3,
    };
    assert_eq!(run(&cfg, &organs3, &stop3).unwrap(), Outcome::Stopped);
    let final_state: SessionState =
        serde_json::from_str(&fs::read_to_string(cfg.state_dir.join(SESSION_FILE)).unwrap()).unwrap();
    assert_eq!(final_state.conversation_id, None);
    assert_eq!(final_state.context_tokens, 0);
    assert!(!final_state.needs_flush);
    assert_eq!(final_state.flush_failures, 0);
}

#[test]
fn hydrogen_driver_daily_turn_cap_brake_isolation_and_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.daily_turn_cap = 1;

    // 2026-12-08T23:59:50Z
    let t_before_midnight = Utc.with_ymd_and_hms(2026, 12, 8, 23, 59, 50).unwrap().timestamp();
    let t0_ms = (t_before_midnight as u64) * 1000;

    let chat = MockChat::new();
    // Turn 1 hits daily_turn_cap=1 AND hits flush_ceiling -> flush must STILL run immediately!
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![delivery(
            1,
            "#swarm:gamecult.org",
            "$cap1",
            "@meta:gamecult.org",
            t0_ms,
            "turn 1",
            Some(Basis::Tag),
        )],
        tail: None,
        tail_gaps: vec![],
    });
    // Delivery 2 arrives before UTC midnight -> held UNACKED by daily_turn_cap!
    let d2 = delivery(
        2,
        "#swarm:gamecult.org",
        "$cap2",
        "@meta:gamecult.org",
        t0_ms + 1000,
        "held until rollover",
        Some(Basis::Tag),
    );
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![d2.clone()],
        tail: None,
        tail_gaps: vec![],
    });
    // Next poll after UTC midnight rollover -> d2 is still unacked, now allowed!
    chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![d2],
        tail: None,
        tail_gaps: vec![],
    });

    let engine = Arc::new(Mutex::new(
        Engine::open(gate_config(dir.path()), chat, t0_ms).unwrap(),
    ));
    let brake = FakeBrake::released();
    let seed = FakeSeed::new("SEED");
    let clock = FakeClock::at(t_before_midnight);
    let stop = AtomicBool::new(false);

    let spawner = ScriptedSpawner::new();
    spawner.push_child(ScriptedChild {
        turns: VecDeque::from([
            ScriptedTurn {
                lines: vec![
                    ChildRead::Line(r#"{"event":"init","conversation_id":"c-cap"}"#.into()),
                    ChildRead::Line(
                        r#"{"event":"step_update","state":"DONE","step_type":"model","subagent_info":null,"usage":{"input_tokens":155000,"cache_read_tokens":0,"output_tokens":0}}"#
                            .into(),
                    ),
                    ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into()),
                ],
                on_write: None,
            },
            // Flush on the cap turn!
            ScriptedTurn {
                lines: vec![ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into())],
                on_write: None,
            },
        ]),
        current: VecDeque::new(),
        writes: Arc::new(Mutex::new(Vec::new())),
        closed: Arc::new(Mutex::new(false)),
        stops: Arc::new(Mutex::new(Vec::new())),
        eof_on_close: true,
    });
    spawner.push_child(ScriptedChild {
        turns: VecDeque::from([ScriptedTurn {
            lines: vec![
                ChildRead::Line(r#"{"event":"init","conversation_id":"c-nextday"}"#.into()),
                ChildRead::Line(r#"{"event":"result","status":"SUCCESS"}"#.into()),
            ],
            on_write: None,
        }]),
        current: VecDeque::new(),
        writes: Arc::new(Mutex::new(Vec::new())),
        closed: Arc::new(Mutex::new(false)),
        stops: Arc::new(Mutex::new(Vec::new())),
        eof_on_close: true,
    });

    let eng_check = Arc::clone(&engine);
    let clock_ptr = &clock;
    *clock.on_sleep.borrow_mut() = Some(Box::new(move |sleep_count| {
        if sleep_count == 1 {
            // While still on 2026-12-08, seq 2 must remain unacked!
            assert_eq!(*eng_check.lock().unwrap().chat.acks.borrow(), vec![1]);
            // Advance past UTC midnight -> 2026-12-09T00:00:05Z.
            clock_ptr.advance_secs(15);
        } else if sleep_count >= 2 {
            stop.store(true, Ordering::Release);
        }
    }));

    let organs = Organs {
        engine: &engine,
        mind: None,
        brake: &brake,
        seed: &seed,
        spawner: &spawner,
        clock: &clock,
    };
    assert_eq!(run(&cfg, &organs, &stop).unwrap(), Outcome::Stopped);
    assert_eq!(*engine.lock().unwrap().chat.acks.borrow(), vec![1, 2]);

    // SystemBrakeCheck: succeeds when swarm.cc is held, fails closed when instance brake is held/absent/undecodable.
    let brake_dir = tempfile::tempdir().unwrap();
    let inst = Slug("nibu".into());
    with_root(brake_dir.path(), || {
        let sys_brake = SystemBrakeCheck;
        assert_eq!(sys_brake.check(&inst), Err(HeldReason::BrakeAbsent));
        let inst_path = control_path(brake_dir.path(), &inst).unwrap();
        ControlWriter::open(&inst_path)
            .unwrap()
            .set_brake(false, Utc::now(), "op")
            .unwrap();
        assert_eq!(sys_brake.check(&inst), Err(HeldReason::BrakeHeld));
        ControlWriter::open(&inst_path)
            .unwrap()
            .set_brake(true, Utc::now(), "op")
            .unwrap();
        SwarmWriter::open(swarm_path(brake_dir.path()))
            .unwrap()
            .set_brake(false, Utc::now(), "op")
            .unwrap();
        assert_eq!(sys_brake.check(&inst), Ok(()));
    });

    // Mid-turn stop signal cleanly stops running child via close_input + stop ladder.
    let stop_mid = AtomicBool::new(false);
    let stops_recorded = Arc::new(Mutex::new(Vec::new()));
    let closed_recorded = Arc::new(Mutex::new(false));
    engine.lock().unwrap().chat.push_pending(ChatPending {
        persona: "nibu".into(),
        deliveries: vec![delivery(
            3,
            "#swarm:gamecult.org",
            "$sig",
            "@meta:gamecult.org",
            t0_ms + 30_000,
            "wake before sigterm",
            Some(Basis::Tag),
        )],
        tail: None,
        tail_gaps: vec![],
    });
    let spawner_sig = ScriptedSpawner::new();
    let stop_mid_ref = &stop_mid;
    spawner_sig.push_child(ScriptedChild {
        turns: VecDeque::from([ScriptedTurn {
            lines: vec![ChildRead::Timeout],
            on_write: Some(Box::new(move |_| {
                stop_mid_ref.store(true, Ordering::Release);
            })),
        }]),
        current: VecDeque::new(),
        writes: Arc::new(Mutex::new(Vec::new())),
        closed: Arc::clone(&closed_recorded),
        stops: Arc::clone(&stops_recorded),
        eof_on_close: false,
    });
    let clock_sig = FakeClock::at(t_before_midnight + 30);
    let organs_sig = Organs {
        engine: &engine,
        mind: None,
        brake: &brake,
        seed: &seed,
        spawner: &spawner_sig,
        clock: &clock_sig,
    };
    assert_eq!(run(&cfg, &organs_sig, &stop_mid).unwrap(), Outcome::Stopped);
    assert!(*closed_recorded.lock().unwrap());
    assert!(stops_recorded.lock().unwrap().contains(&ChildStop::Interrupt));
}

#[test]
fn hydrogen_driver_bwrap_sandbox_and_fake_agy_gate_integration() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    let socket_dir = dir.path().join("sock");
    let oauth_src = dir.path().join("cred-agy-oauth");
    fs::write(&oauth_src, b"super-secret-oauth-token").unwrap();

    // 1. OAuth staging + permissions.
    let prepared = prepare_home_and_oauth(&state_dir, Some(&oauth_src)).unwrap();
    let staged = prepared.agy_home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    assert_eq!(fs::read_to_string(&staged).unwrap(), "super-secret-oauth-token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let cli_mode = fs::metadata(staged.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        let work_mode = fs::metadata(&prepared.work_dir).unwrap().permissions().mode() & 0o777;
        let tok_mode = fs::metadata(&staged).unwrap().permissions().mode() & 0o777;
        assert_eq!(cli_mode, 0o700);
        assert_eq!(work_mode, 0o750);
        assert_eq!(tok_mode, 0o600);
    }
    // Missing OAuth source fails without leaking token contents.
    let missing = dir.path().join("no-such-oauth");
    let err = prepare_home_and_oauth(&state_dir, Some(&missing)).unwrap_err().to_string();
    assert!(!err.contains("super-secret-oauth-token"));

    // 2. bwrap_args verification.
    let spec = SandboxSpec {
        instance: Slug("nibu".into()),
        huginn_endpoint: "rudp://10.77.0.1:18878".into(),
        huginn_session: "nibu-hydrogen".into(),
        model: DEFAULT_MODEL.into(),
        conversation_id: Some("conv-42".into()),
        agy_home: prepared.agy_home.clone(),
        work_dir: prepared.work_dir.clone(),
        socket_dir: socket_dir.clone(),
        agy_program: "agy".into(),
        path_env: SANDBOX_PATH.into(),
    };
    let argv = bwrap_args(&spec);
    let pos = |needle: &str| argv.iter().position(|a| a == needle);
    assert!(!argv.iter().any(|a| a == "-p"), "must never pass -p: {argv:?}");
    assert!(argv.windows(2).any(|w| w == ["--input-format", "stream-json"]));
    assert!(argv.windows(2).any(|w| w == ["--output-format", "stream-json"]));
    assert!(argv.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(argv.windows(2).any(|w| w == ["--conversation", "conv-42"]));
    assert!(argv.windows(2).any(|w| w == ["--tmpfs", "/etc/gamecult"]));
    assert!(argv.windows(2).any(|w| w == ["--tmpfs", "/run"]));
    assert!(argv.windows(3).any(|w| w == ["--ro-bind", "/opt/gamecult/agy", "/opt/gamecult/agy"]));
    assert!(argv.windows(3).any(|w| w == ["--ro-bind", "/opt/gamecult/huginn", "/opt/gamecult/huginn"]));
    assert!(pos("/etc/gamecult").unwrap() > pos("/etc").unwrap());
    assert!(pos("/run/mind-chat").unwrap() > pos("/run").unwrap());
    assert!(argv.windows(3).any(|w| w == ["--setenv", "HOME", SANDBOX_HOME]));
    assert!(argv.windows(3).any(|w| w == ["--setenv", "AGY_CLI_DISABLE_AUTO_UPDATE", "true"]));
    assert!(argv.windows(3).any(|w| w == ["--setenv", "MIND_CHAT_SOCKET", SANDBOX_CHAT_SOCKET]));
    assert!(!argv.iter().any(|a| a.contains("BIFROST_CHAT_KEY_FILE") || a.contains("BIFROST_CHAT_ENDPOINT")));

    // 3. Unix end-to-end test: real 0600 Unix gate socket + real shell child + driver loop.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let mut cfg = test_config(dir.path());
        cfg.oauth_file = Some(oauth_src);
        let t0_s = 1_765_700_000_i64;
        let t0_ms = (t0_s as u64) * 1000;

        let chat = MockChat::new();
        chat.push_pending(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![delivery(
                1,
                "#swarm:gamecult.org",
                "$u1",
                "@meta:gamecult.org",
                t0_ms + 1000,
                "hello over unix gate",
                Some(Basis::Tag),
            )],
            tail: None,
            tail_gaps: vec![],
        });
        chat.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$reply1".into()),
            refusal: None,
            newer: vec![],
        }));

        let engine = Arc::new(Mutex::new(
            Engine::open(gate_config(dir.path()), chat, t0_ms).unwrap(),
        ));
        let sock_path = socket_dir.join("gate.sock");
        let listener = bind_gate(&sock_path).unwrap();
        assert_eq!(fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777, 0o600);

        let gate_stop = Arc::new(AtomicBool::new(false));
        let gate_stop_srv = Arc::clone(&gate_stop);
        let gate_eng = Arc::clone(&engine);
        let gate_thread = std::thread::spawn(move || serve_bound(listener, &gate_eng, &gate_stop_srv, || t0_ms));

        // Real shell script acting as fake agy (reads user JSON line on stdin, emits init/step/result).
        let script = dir.path().join("fake-agy.sh");
        fs::write(
            &script,
            "#!/bin/sh\nIFS= read -r line || exit 1\nprintf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"real-sh-cid\"}'\nprintf '%s\\n' '{\"event\":\"step_update\",\"state\":\"DONE\",\"step_type\":\"model\",\"subagent_info\":null,\"usage\":{\"input_tokens\":50,\"cache_read_tokens\":10,\"output_tokens\":5}}'\nprintf '%s\\n' '{\"event\":\"result\",\"status\":\"SUCCESS\"}'\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        struct RealShellSpawner {
            script: PathBuf,
            sock: PathBuf,
        }
        impl AgySpawner for RealShellSpawner {
            fn spawn(&self, _spec: &SandboxSpec) -> Result<Box<dyn AgyChild>> {
                // Verify gate socket responds over MIND_CHAT_SOCKET (simulating sandboxed mind-chat).
                let ans = call_socket(
                    &self.sock,
                    &GateRequest::Say {
                        room: "#swarm:gamecult.org".into(),
                        text: Some("hi from sandbox".into()),
                        resend: None,
                    },
                )?;
                assert_eq!(ans.exit, 0, "{}", ans.stderr);

                let mut cmd = Command::new(&self.script);
                cmd.stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit())
                    .env_clear()
                    .env("MIND_CHAT_SOCKET", &self.sock);
                cmd.process_group(0);
                let mut child = cmd.spawn()?;
                let stdin = child.stdin.take();
                let stdout = child.stdout.take().unwrap();
                let (tx, rx) = std::sync::mpsc::channel();
                let tx_lines = tx.clone();
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    for line in std::io::BufReader::new(stdout).split(b'\n') {
                        let Ok(b) = line else { break };
                        let _ = tx_lines.send(ChildRead::Line(String::from_utf8_lossy(&b).into_owned()));
                    }
                    let _ = tx_lines.send(ChildRead::Eof);
                });
                std::thread::spawn(move || {
                    let _ = tx.send(ChildRead::Exited(child.wait().ok().and_then(|s| s.code())));
                });
                struct ShChild {
                    stdin: Option<std::process::ChildStdin>,
                    rx: std::sync::mpsc::Receiver<ChildRead>,
                }
                impl AgyChild for ShChild {
                    fn write_line(&mut self, line: &str) -> Result<()> {
                        use std::io::Write;
                        let s = self.stdin.as_mut().unwrap();
                        s.write_all(line.as_bytes())?;
                        s.write_all(b"\n")?;
                        s.flush()?;
                        Ok(())
                    }
                    fn close_input(&mut self) {
                        self.stdin = None;
                    }
                    fn next(&mut self, timeout: Duration) -> ChildRead {
                        self.rx.recv_timeout(timeout).unwrap_or(ChildRead::Timeout)
                    }
                    fn stop(&mut self, _how: ChildStop) -> bool {
                        true
                    }
                }
                Ok(Box::new(ShChild { stdin, rx }))
            }
        }

        let spawner = RealShellSpawner {
            script,
            sock: sock_path.clone(),
        };
        let brake = FakeBrake::released();
        let seed = FakeSeed::new("SEED-SH");
        let clock = FakeClock::at(t0_s);
        let driver_stop = AtomicBool::new(false);
        *clock.on_sleep.borrow_mut() = Some(Box::new(|c| {
            if c >= 1 {
                driver_stop.store(true, Ordering::Release);
            }
        }));

        let organs = Organs {
            engine: &engine,
            mind: None,
            brake: &brake,
            seed: &seed,
            spawner: &spawner,
            clock: &clock,
        };
        assert_eq!(run(&cfg, &organs, &driver_stop).unwrap(), Outcome::Stopped);
        gate_stop.store(true, Ordering::Release);
        gate_thread.join().unwrap().unwrap();

        assert_eq!(*engine.lock().unwrap().chat.acks.borrow(), vec![1]);
        let st: SessionState =
            serde_json::from_str(&fs::read_to_string(cfg.state_dir.join(SESSION_FILE)).unwrap()).unwrap();
        assert_eq!(st.conversation_id.as_deref(), Some("real-sh-cid"));
        assert_eq!(st.context_tokens, 65);
    }
}
