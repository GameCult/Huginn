//! Subprocess boundary checks for `mind-persona-hydrogen` and `mind-chat` over `MIND_CHAT_SOCKET`.

use std::process::{Command, Output};

fn run_bin(envs: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mind-persona-hydrogen"))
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
fn mind_persona_hydrogen_binary_usage_and_misconfigured_exit() {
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
}
