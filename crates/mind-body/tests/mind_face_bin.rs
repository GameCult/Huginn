//! Subprocess boundary checks for `mind-face` and `mind-chat` over `MIND_CHAT_SOCKET`.

use std::process::{Command, Output};

fn run_bin(envs: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mind-face"))
        .args(args)
        .env_clear()
        .envs(envs.iter().copied())
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn mind_face_binary_usage_and_misconfigured_exit() {
    for help in [&["--help"][..], &["-h"][..], &["help"][..]] {
        let out = run_bin(&[], help);
        assert_eq!(out.status.code(), Some(0), "{help:?}: {}", text(&out.stderr));
        assert!(text(&out.stdout).contains("usage:"), "{}", text(&out.stdout));
    }

    let missing = run_bin(&[], &[]);
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing.stderr));
    assert!(
        text(&missing.stderr).starts_with("Misconfigured:"),
        "{}",
        text(&missing.stderr)
    );

    let missing_key = run_bin(
        &[
            ("EUREKA_INSTANCE", "nibu"),
            ("HUGINN_ENDPOINT", "rudp://127.0.0.1:18878"),
            ("STATE_DIRECTORY", "/tmp/state"),
            ("BIFROST_CHAT_ENDPOINT", "rudp://127.0.0.1:17884"),
            ("BIFROST_CHAT_KEY_FILE", ""),
        ],
        &[],
    );
    assert_eq!(missing_key.status.code(), Some(2), "{}", text(&missing_key.stderr));
    assert!(
        text(&missing_key.stderr).contains("BIFROST_CHAT_KEY_FILE is not set"),
        "{}",
        text(&missing_key.stderr)
    );
}

#[cfg(unix)]
#[test]
fn fake_agy_script_invokes_real_mind_chat_over_gate_socket() {
    use std::collections::VecDeque;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyhow::{Result, bail};
    use chrono::{DateTime, Utc};
    use eureka_pipeline::Slug;
    use mind_body::chat_client::{
        Basis, Chat, ChatDelivery, ChatFetchReceipt, ChatFetchRequest, ChatKickReceipt,
        ChatKickRequest, ChatOpenDirectReceipt, ChatOpenDirectRequest, ChatPending, ChatRead,
        ChatRedactReceipt, ChatRedactRequest, ChatSendReceipt, ChatSendRequest, Form, ReplyLink,
    };
    use mind_body::chat_gate::Config as GateConfig;
    use mind_body::control::HeldReason;
    use mind_body::face_session::{
        AgyChild, AgySpawner, BrakeCheck, ChildRead, ChildStop, Clock, Config,
        DEFAULT_MOD_BATCH_SIZE, DEFAULT_MOD_BATCH_WINDOW_S, DEFAULT_MODEL, Mode, Outcome,
        SANDBOX_PATH, SandboxSpec, SeedSource, SessionState, SESSION_FILE, serve_and_run,
    };

    struct TestChat {
        pending: Mutex<VecDeque<ChatPending>>,
        acks: Arc<Mutex<Vec<u64>>>,
        sent_texts: Arc<Mutex<Vec<String>>>,
        stop_after_empty: &'static AtomicBool,
    }

    impl Chat for TestChat {
        fn pending(&self, after_seq: u64) -> Result<ChatPending> {
            match self.pending.lock().unwrap().pop_front() {
                Some(p) => Ok(p),
                None => {
                    if after_seq == 0 || !self.acks.lock().unwrap().is_empty() {
                        self.stop_after_empty.store(true, Ordering::Release);
                    }
                    Ok(ChatPending {
                        persona: "nibu".into(),
                        deliveries: vec![],
                        tail: None,
                        tail_gaps: vec![],
                    })
                }
            }
        }
        fn send(&self, req: &ChatSendRequest) -> Result<ChatSendReceipt> {
            self.sent_texts.lock().unwrap().push(req.text.clone());
            Ok(ChatSendReceipt {
                request_id: req.request_id.clone(),
                event_id: Some("$posted-1".into()),
                refusal: None,
                newer: vec![],
            })
        }
        fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
            bail!("unused")
        }
        fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
            bail!("unused")
        }
        fn redact(&self, _: &ChatRedactRequest) -> Result<ChatRedactReceipt> {
            bail!("unused")
        }
        fn kick(&self, _: &ChatKickRequest) -> Result<ChatKickReceipt> {
            bail!("unused")
        }
        fn ack(&self, through: u64) -> Result<()> {
            self.acks.lock().unwrap().push(through);
            Ok(())
        }
        fn read(&self, _: &ChatRead) -> Result<()> {
            Ok(())
        }
    }

    struct OkBrake;
    impl BrakeCheck for OkBrake {
        fn check(&self, _: &Slug) -> std::result::Result<(), HeldReason> {
            Ok(())
        }
    }
    struct FixedSeed;
    impl SeedSource for FixedSeed {
        fn seed(&self, _: &Slug) -> Result<String> {
            Ok("SEED-BIN".into())
        }
    }
    struct RealClock;
    impl Clock for RealClock {
        fn now(&self) -> DateTime<Utc> {
            Utc::now()
        }
        fn sleep(&self, d: Duration) {
            std::thread::sleep(d.min(Duration::from_millis(5)));
        }
    }
    struct ScriptSpawner {
        script: PathBuf,
        sock: PathBuf,
        mind_chat_bin: PathBuf,
        chat_out: PathBuf,
    }
    impl AgySpawner for ScriptSpawner {
        fn spawn(&self, _: &SandboxSpec) -> Result<Box<dyn AgyChild>> {
            let mut cmd = Command::new(&self.script);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .env_clear()
                .env("MIND_CHAT_SOCKET", &self.sock)
                .env("MIND_CHAT_BIN", &self.mind_chat_bin)
                .env("CHAT_OUT", &self.chat_out);
            cmd.process_group(0);
            let mut child = cmd.spawn()?;
            let stdin = child.stdin.take();
            let stdout = child.stdout.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let tx_lines = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).split(b'\n') {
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
                fn stop(&mut self, _: ChildStop) -> bool {
                    true
                }
            }
            Ok(Box::new(ShChild { stdin, rx }))
        }
    }

    static BIN_TEST_STOP: AtomicBool = AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    let socket_dir = dir.path().join("sock");
    let sock_path = socket_dir.join("gate.sock");
    let chat_out = dir.path().join("mind-chat.out");
    let script = dir.path().join("fake-agy.sh");
    fs::write(
        &script,
        "#!/bin/sh\nset -e\nIFS= read -r line\n\"$MIND_CHAT_BIN\" status >\"$CHAT_OUT\"\n\"$MIND_CHAT_BIN\" say --room '#swarm:gamecult.org' --text 'hello via mind-chat' >>\"$CHAT_OUT\"\nprintf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"bin-cid-1\",\"init\":{\"model\":\"gemini-helium-medium\"}}'\nprintf '%s\\n' '{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"bin-cid-1\",\"step_index\":1,\"state\":\"DONE\",\"step_type\":\"agent_response\",\"subagent_info\":null,\"usage\":{\"input_tokens\":10,\"cache_read_tokens\":20,\"output_tokens\":3}}}'\nprintf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"bin-cid-1\",\"status\":\"SUCCESS\"}}'\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let acks = Arc::new(Mutex::new(Vec::new()));
    let sent_texts = Arc::new(Mutex::new(Vec::new()));
    let now_ms = u64::try_from(Utc::now().timestamp_millis()).unwrap();
    let chat = TestChat {
        pending: Mutex::new(VecDeque::from([ChatPending {
            persona: "nibu".into(),
            deliveries: vec![ChatDelivery {
                seq: 1,
                room_alias: "#swarm:gamecult.org".into(),
                room_id: "!swarm:gamecult.org".into(),
                event_id: "$ev-bin-1".into(),
                sender: "@meta:gamecult.org".into(),
                sender_display: "Meta".into(),
                text: "hey nibu".into(),
                at_unix_ms: now_ms,
                context: vec![],
                mentions: vec![],
                is_direct: false,
                image: None,
                basis: Some(Basis::Tag),
                form: Form::Message,
                reply_to: ReplyLink::Absent,
            }],
            tail: None,
            tail_gaps: vec![],
        }])),
        acks: Arc::clone(&acks),
        sent_texts: Arc::clone(&sent_texts),
        stop_after_empty: &BIN_TEST_STOP,
    };

    let cfg = Config {
        mode: Mode::Persona,
        instance: Slug("nibu".into()),
        state_dir: state_dir.clone(),
        socket_path: sock_path.clone(),
        huginn_endpoint: Some("rudp://10.77.0.1:18878".into()),
        huginn_session: Some("nibu-face".into()),
        mind_chat_bin: None,
        mod_rooms: Vec::new(),
        mod_prompt_file: None,
        mod_batch_window_s: DEFAULT_MOD_BATCH_WINDOW_S,
        mod_batch_size: DEFAULT_MOD_BATCH_SIZE,
        model: DEFAULT_MODEL.into(),
        oauth_file: None,
        forge_token_file: None,
        forge_user: None,
        flush_ceiling: 155_000,
        idle_flush_s: 86_400,
        daily_turn_cap: 60,
        continuous: false,
        continuous_cooldown_s: 20,
        poll_s: 0,
        turn_idle_timeout_s: 30,
        turn_max_timeout_s: 60,
        max_flush_failures: 3,
        agy_program: "agy".into(),
        path_env: SANDBOX_PATH.into(),
        telemetry_file: None,
        telemetry_dir: None,
    };
    let gate_cfg = GateConfig {
        instance: Slug("nibu".into()),
        state_dir: state_dir.clone(),
        minds: vec!["@nibu:gamecult.org".into()],
        operators: vec!["@meta:gamecult.org".into()],
        own_sender: "@nibu:gamecult.org".into(),
        daily_cap: Some(50),
        mod_rooms: Vec::new(),
        mod_audit_room: None,
        protected_users: Vec::new(),
        daily_mod_cap: None,
    };
    let spawner = ScriptSpawner {
        script,
        sock: sock_path,
        mind_chat_bin: PathBuf::from(env!("CARGO_BIN_EXE_mind-chat")),
        chat_out: chat_out.clone(),
    };

    let outcome = serve_and_run(
        &cfg,
        gate_cfg,
        chat,
        None,
        &OkBrake,
        &FixedSeed,
        &spawner,
        &RealClock,
        &BIN_TEST_STOP,
    )
    .unwrap();
    assert_eq!(outcome, Outcome::Stopped);
    assert_eq!(*acks.lock().unwrap(), vec![1]);
    assert_eq!(*sent_texts.lock().unwrap(), vec!["hello via mind-chat"]);
    let out_text = fs::read_to_string(&chat_out).unwrap();
    assert!(out_text.contains("instance nibu"), "{out_text}");
    assert!(out_text.contains("Posted $posted-1"), "{out_text}");
    let st: SessionState =
        serde_json::from_str(&fs::read_to_string(state_dir.join(SESSION_FILE)).unwrap()).unwrap();
    assert_eq!(st.conversation_id.as_deref(), Some("bin-cid-1"));
    assert_eq!(st.context_tokens, 33);
}
