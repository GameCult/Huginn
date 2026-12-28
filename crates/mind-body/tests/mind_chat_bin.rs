//! Subprocess boundary checks for the `mind-chat` binary (`main`, `setting`, `required_env`, `run_gate`, `MIND_CHAT_SOCKET`).

use std::process::{Command, Output};

fn run(envs: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mind-chat"))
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
fn mind_chat_binary_modes_env_handling_and_usage() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Empty args and --help print usage and exit 0.
    for help_args in [&[][..], &["--help"][..]] {
        let out = run(&[], help_args);
        assert_eq!(out.status.code(), Some(0), "{help_args:?}: {}", text(&out.stderr));
        assert!(text(&out.stdout).contains("usage:"), "{}", text(&out.stdout));
    }

    // 2. Client usage errors exit 2, and `mind-chat ban` does not exist.
    let bad_client = run(&[], &["say", "--room", "#r:x"]);
    assert_eq!(bad_client.status.code(), Some(2), "{}", text(&bad_client.stderr));
    assert!(text(&bad_client.stderr).starts_with("InvalidInput:"), "{}", text(&bad_client.stderr));

    let ban_cmd = run(&[], &["ban", "--room", "#r:x", "--user", "@u:x", "--reason", "spam"]);
    assert_eq!(ban_cmd.status.code(), Some(2), "{}", text(&ban_cmd.stderr));
    assert!(text(&ban_cmd.stderr).starts_with("InvalidInput:"), "{}", text(&ban_cmd.stderr));

    // 3. `gate` dispatches cleanly and validates required settings (no ok(()) bypass).
    let bad_gate = run(&[], &["gate", "--unknown"]);
    assert_eq!(bad_gate.status.code(), Some(2));
    assert!(text(&bad_gate.stderr).starts_with("mind-chat:"), "{}", text(&bad_gate.stderr));

    let sock_path = dir.path().join("gate.sock");
    let state_dir = dir.path().join("state");
    let missing_endpoint = run(
        &[],
        &[
            "gate",
            "--instance",
            "nibu",
            "--socket",
            sock_path.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--own-sender",
            "@nibu:gamecult.org",
        ],
    );
    assert_eq!(missing_endpoint.status.code(), Some(2));
    assert!(
        text(&missing_endpoint.stderr).contains("BIFROST_CHAT_ENDPOINT is not set"),
        "{}",
        text(&missing_endpoint.stderr)
    );

    // 4. Empty MIND_CHAT_SOCKET falls back to direct mode (Misconfigured exit 2);
    //    missing socket path connects over Unix socket (Unavailable exit 3).
    for envs in [&[][..], &[("MIND_CHAT_SOCKET", "")][..]] {
        let empty_sock = run(envs, &["status"]);
        assert_eq!(empty_sock.status.code(), Some(2), "{envs:?}: {}", text(&empty_sock.stderr));
        assert!(
            text(&empty_sock.stderr).contains("EUREKA_INSTANCE is not set"),
            "{}",
            text(&empty_sock.stderr)
        );
    }

    let missing_sock = run(&[("MIND_CHAT_SOCKET", sock_path.to_str().unwrap())], &["status"]);
    assert_eq!(missing_sock.status.code(), Some(3));
    assert!(text(&missing_sock.stderr).starts_with("Unavailable:"), "{}", text(&missing_sock.stderr));

    // 5. Direct mode checks BIFROST_CHAT_KEY_FILE via required_env (Misconfigured exit 2, not Unavailable).
    let missing_key = run(
        &[
            ("EUREKA_INSTANCE", "nibu"),
            ("STATE_DIRECTORY", state_dir.to_str().unwrap()),
            ("BIFROST_CHAT_ENDPOINT", "rudp://127.0.0.1:9"),
        ],
        &["status"],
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
fn mind_chat_client_relays_socket_stdout_stderr_and_exit_code() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("mock-gate.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let srv = std::thread::spawn(move || {
        for reply in [
            r#"{"exit":0,"stdout":"ok-status","stderr":""}"#,
            r#"{"exit":1,"stdout":"","stderr":"refused-detail"}"#,
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            writeln!(stream, "{reply}").unwrap();
            stream.flush().unwrap();
        }
    });

    let ok = run(&[("MIND_CHAT_SOCKET", sock.to_str().unwrap())], &["status"]);
    assert_eq!(ok.status.code(), Some(0));
    assert_eq!(text(&ok.stdout), "ok-status\n");
    assert_eq!(text(&ok.stderr), "");

    let refused = run(&[("MIND_CHAT_SOCKET", sock.to_str().unwrap())], &["pending"]);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(text(&refused.stdout), "");
    assert_eq!(text(&refused.stderr), "refused-detail\n");

    srv.join().unwrap();
}

#[cfg(unix)]
#[test]
fn mind_chat_poll_inbox_hook_protojson_contract() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("mock-hook.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let srv = std::thread::spawn(move || {
        let mut received = Vec::new();
        for reply in [
            r#"{"exit":0,"stdout":"","stderr":""}"#,
            r#"{"exit":0,"stdout":"line1\n\"quoted\"","stderr":""}"#,
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            received.push(line);
            writeln!(stream, "{reply}").unwrap();
            stream.flush().unwrap();
        }
        received
    });

    let run_hook = |stdin_bytes: &[u8]| -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_mind-chat"))
            .args(["poll-inbox", "--hook", "pre-invocation"])
            .env_clear()
            .env("MIND_CHAT_SOCKET", &sock)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin_bytes).unwrap();
        child.wait_with_output().unwrap()
    };

    let empty_out = run_hook(br#"{"conversationId":"cid-empty"}"#);
    assert_eq!(empty_out.status.code(), Some(0));
    assert_eq!(text(&empty_out.stdout), "{}\n");

    let non_empty_out = run_hook(br#"{"conversationId":"cid-hook-1","invocationNum":1}"#);
    assert_eq!(non_empty_out.status.code(), Some(0));
    let stdout = text(&non_empty_out.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!({
            "injectSteps": [
                {
                    "systemMessage": {
                        "systemMessage": "line1\n\"quoted\""
                    }
                }
            ]
        })
    );
    assert!(!stdout.contains(&["additional", "Context"].concat()));

    let received = srv.join().unwrap();
    assert!(received[0].contains("\"conversation_id\":\"cid-empty\""), "{}", received[0]);
    assert!(received[1].contains("\"conversation_id\":\"cid-hook-1\""), "{}", received[1]);
}
