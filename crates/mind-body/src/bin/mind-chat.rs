//! `mind-chat`: dual-mode Matrix mouth gate and sandbox/host client CLI.
//!
//! Host gate mode (outside `bwrap`):
//!   `mind-chat gate --instance <slug> --socket <path> --state-dir <dir> --minds <csv> --operators <csv> --own-sender <mxid> [--daily-cap <n>] [--mod-rooms <csv>] [--mod-audit-room <room>] [--protected-users <csv>] [--daily-mod-cap <n>]`
//!
//! Client modes (sandboxed via `MIND_CHAT_SOCKET`, or direct host RUDP when unset):
//!   `mind-chat pending [--ack]`
//!   `mind-chat tail [--room <room>]`
//!   `mind-chat say --room <room> (--text <text> | --resend <request_id>) [--pose <label>]`
//!   `mind-chat ack --through <seq>`
//!   `mind-chat mark-read --room <room_id> --event <event_id> --at <unix_ms>`
//!   `mind-chat open-direct --user <mxid> --text <text> [--pose <label>]`
//!   `mind-chat redact --room <room> --event <event_id> --reason <reason>`
//!   `mind-chat kick --room <room> --user <mxid> --reason <reason>`
//!   `mind-chat poll-inbox [--hook pre-invocation]`
//!   `mind-chat status`

use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use eureka_pipeline::Slug;
use mind_body::chat_gate::{Answer, Config, Engine, Request, acquire_instance_lock, call_socket, serve_gate};
use mind_body::chat_rudp::{RudpChat, connection_id};

const CHAT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_HOOK_STDIN_BYTES: u64 = 1024 * 1024;

const USAGE: &str = "\
usage:
  mind-chat gate --instance <slug> --socket <path> --state-dir <dir> --minds <csv> --operators <csv> --own-sender <mxid> [--daily-cap <n>] [--mod-rooms <csv>] [--mod-audit-room <room>] [--protected-users <csv>] [--daily-mod-cap <n>]
  mind-chat pending [--ack]
  mind-chat tail [--room <room>]
  mind-chat say --room <room> (--text <text> | --resend <request_id>) [--pose <label>]
  mind-chat ack --through <seq>
  mind-chat mark-read --room <room_id> --event <event_id> --at <unix_ms>
  mind-chat open-direct --user <mxid> --text <text> [--pose <label>]
  mind-chat redact --room <room> --event <event_id> --reason <reason>
  mind-chat kick --room <room> --user <mxid> --reason <reason>
  mind-chat poll-inbox [--hook pre-invocation]
  mind-chat status";

#[cfg(unix)]
fn restrict_umask() {
    // SAFETY: umask only sets this process's file-creation mask.
    unsafe {
        libc::umask(0o077);
    }
}

#[cfg(not(unix))]
fn restrict_umask() {}

#[allow(clippy::disallowed_methods, reason = "the binary reads its own environment, and hands it to the library")]
fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn required_env(name: &str) -> Result<String> {
    setting(name).ok_or_else(|| anyhow!("{name} is not set"))
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

fn now_ms() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

fn open_rudp(instance: &str) -> Result<RudpChat> {
    let endpoint_raw = required_env("BIFROST_CHAT_ENDPOINT")?;
    let endpoint: SocketAddr = endpoint_raw
        .strip_prefix("rudp://")
        .and_then(|addr| addr.parse().ok())
        .ok_or_else(|| anyhow!("BIFROST_CHAT_ENDPOINT is not rudp://<ip>:<port>"))?;
    let key_path = required_env("BIFROST_CHAT_KEY_FILE")?;
    let key_text = std::fs::read_to_string(&key_path)
        .with_context(|| format!("failed to read BIFROST_CHAT_KEY_FILE {key_path}"))?;
    let conn_id = connection_id(&key_text);
    Ok(RudpChat::new(endpoint, conn_id, instance, CHAT_TIMEOUT).with_reply_link(true))
}

fn parse_gate_args(args: &[String], get_env: &dyn Fn(&str) -> Option<String>) -> Result<(Config, PathBuf)> {
    let (
        mut instance,
        mut socket,
        mut state_dir,
        mut minds,
        mut operators,
        mut own_sender,
        mut daily_cap,
        mut mod_rooms,
        mut mod_audit_room,
        mut protected_users,
        mut daily_mod_cap,
    ) = (None, None, None, None, None, None, None, None, None, None, None);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"));
        match flag.as_str() {
            "--instance" => instance = Some(val()?),
            "--socket" => socket = Some(PathBuf::from(val()?)),
            "--state-dir" => state_dir = Some(PathBuf::from(val()?)),
            "--minds" => minds = Some(split_csv(&val()?)),
            "--operators" => operators = Some(split_csv(&val()?)),
            "--own-sender" => own_sender = Some(val()?),
            "--daily-cap" => {
                let parsed: u32 = val()?.parse().map_err(|_| anyhow!("--daily-cap must be an integer"))?;
                daily_cap = Some(parsed);
            }
            "--mod-rooms" => mod_rooms = Some(split_csv(&val()?)),
            "--mod-audit-room" => mod_audit_room = Some(val()?),
            "--protected-users" => protected_users = Some(split_csv(&val()?)),
            "--daily-mod-cap" => {
                let parsed: u32 = val()?.parse().map_err(|_| anyhow!("--daily-mod-cap must be an integer"))?;
                daily_mod_cap = Some(parsed);
            }
            _ => bail!("{USAGE}"),
        }
    }
    let instance = Slug(instance.ok_or_else(|| anyhow!("--instance is required"))?);
    let socket = socket.ok_or_else(|| anyhow!("--socket is required"))?;
    let state_dir = state_dir.ok_or_else(|| anyhow!("--state-dir is required"))?;
    let minds = minds.unwrap_or_else(|| get_env("MIND_PERSONA_MINDS").map(|s| split_csv(&s)).unwrap_or_default());
    let operators =
        operators.unwrap_or_else(|| get_env("MIND_PERSONA_OPERATOR").map(|s| split_csv(&s)).unwrap_or_default());
    let own_sender = own_sender
        .or_else(|| get_env("MIND_PERSONA_SELF_SENDER"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("--own-sender is required"))?;
    let daily_cap = match daily_cap {
        Some(cap) => Some(cap),
        None => get_env("MIND_CHAT_DAILY_CAP")
            .map(|v| v.parse::<u32>().map_err(|_| anyhow!("MIND_CHAT_DAILY_CAP must be an integer")))
            .transpose()?,
    };
    let mod_rooms = mod_rooms.unwrap_or_else(|| get_env("MIND_MOD_ROOMS").map(|s| split_csv(&s)).unwrap_or_default());
    let mod_audit_room = mod_audit_room
        .or_else(|| get_env("MIND_MOD_AUDIT_ROOM"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let protected_users = protected_users
        .unwrap_or_else(|| get_env("MIND_MOD_PROTECTED_USERS").map(|s| split_csv(&s)).unwrap_or_default());
    let daily_mod_cap = match daily_mod_cap {
        Some(cap) => Some(cap),
        None => get_env("MIND_MOD_DAILY_CAP")
            .map(|v| v.parse::<u32>().map_err(|_| anyhow!("MIND_MOD_DAILY_CAP must be an integer")))
            .transpose()?,
    };
    Ok((
        Config {
            instance,
            state_dir,
            minds,
            operators,
            own_sender,
            daily_cap,
            mod_rooms,
            mod_audit_room,
            protected_users,
            daily_mod_cap,
        },
        socket,
    ))
}

fn run_gate(args: &[String]) -> Result<()> {
    let (config, socket) = parse_gate_args(args, &setting)?;
    let chat = open_rudp(&config.instance.0)?;
    serve_gate(config, chat, &socket, now_ms)
}

fn parse_poll_inbox_args(args: &[String]) -> Result<bool> {
    let mut hook_pre_invocation = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--hook" => {
                let val = it.next().ok_or_else(|| anyhow!("{USAGE}"))?;
                if hook_pre_invocation || val != "pre-invocation" {
                    bail!("{USAGE}");
                }
                hook_pre_invocation = true;
            }
            _ => bail!("{USAGE}"),
        }
    }
    Ok(hook_pre_invocation)
}

fn read_pre_invocation_conversation_id(reader: impl Read) -> Option<String> {
    let mut buf = Vec::new();
    if reader.take(MAX_HOOK_STDIN_BYTES + 1).read_to_end(&mut buf).is_err() {
        return None;
    }
    if buf.len() as u64 > MAX_HOOK_STDIN_BYTES {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&buf).ok()?;
    val.get("conversationId")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn format_pre_invocation_stdout(stdout: &str) -> Result<String> {
    if stdout.is_empty() {
        return Ok("{}".to_string());
    }
    serde_json::to_string(&serde_json::json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": stdout
                }
            }
        ]
    }))
    .context("failed to encode PreInvocation protojson")
}

fn parse_client_request(cmd: &str, args: &[String]) -> Result<Request> {
    let mut it = args.iter();
    match cmd {
        "pending" => {
            let mut ack = false;
            for flag in it {
                match flag.as_str() {
                    "--ack" if !ack => ack = true,
                    _ => bail!("{USAGE}"),
                }
            }
            Ok(Request::Pending { ack })
        }
        "tail" => {
            let mut room = None;
            while let Some(flag) = it.next() {
                match flag.as_str() {
                    "--room" => {
                        let val = it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"))?;
                        if room.replace(val).is_some() {
                            bail!("{USAGE}");
                        }
                    }
                    _ => bail!("{USAGE}"),
                }
            }
            Ok(Request::Tail { room })
        }
        "say" => {
            let (mut room, mut text, mut resend, mut pose) = (None, None, None, None);
            while let Some(flag) = it.next() {
                let val = it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"))?;
                let slot = match flag.as_str() {
                    "--room" => &mut room,
                    "--text" => &mut text,
                    "--resend" => &mut resend,
                    "--pose" => &mut pose,
                    _ => bail!("{USAGE}"),
                };
                if slot.replace(val).is_some() {
                    bail!("{USAGE}");
                }
            }
            let room = room.ok_or_else(|| anyhow!("{USAGE}"))?;
            if text.is_some() == resend.is_some() {
                bail!("{USAGE}");
            }
            if resend.is_some() && pose.is_some() {
                bail!("--pose cannot be combined with --resend");
            }
            Ok(Request::Say { room, text, resend, pose })
        }
        "ack" => {
            let mut through = None;
            while let Some(flag) = it.next() {
                match flag.as_str() {
                    "--through" => {
                        let raw = it.next().ok_or_else(|| anyhow!("{USAGE}"))?;
                        let parsed = raw.parse::<u64>().map_err(|_| anyhow!("--through must be u64"))?;
                        if through.replace(parsed).is_some() {
                            bail!("{USAGE}");
                        }
                    }
                    _ => bail!("{USAGE}"),
                }
            }
            Ok(Request::Ack { through: through.ok_or_else(|| anyhow!("{USAGE}"))? })
        }
        "mark-read" => {
            let (mut room, mut event, mut at) = (None, None, None);
            while let Some(flag) = it.next() {
                let val = it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"))?;
                match flag.as_str() {
                    "--room" => {
                        if room.replace(val).is_some() {
                            bail!("{USAGE}");
                        }
                    }
                    "--event" => {
                        if event.replace(val).is_some() {
                            bail!("{USAGE}");
                        }
                    }
                    "--at" => {
                        let parsed = val.parse::<u64>().map_err(|_| anyhow!("--at must be u64"))?;
                        if at.replace(parsed).is_some() {
                            bail!("{USAGE}");
                        }
                    }
                    _ => bail!("{USAGE}"),
                }
            }
            Ok(Request::MarkRead {
                room: room.ok_or_else(|| anyhow!("{USAGE}"))?,
                event: event.ok_or_else(|| anyhow!("{USAGE}"))?,
                at_unix_ms: at.ok_or_else(|| anyhow!("{USAGE}"))?,
            })
        }
        "open-direct" => {
            let (mut user, mut text, mut pose) = (None, None, None);
            while let Some(flag) = it.next() {
                let val = it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"))?;
                let slot = match flag.as_str() {
                    "--user" => &mut user,
                    "--text" => &mut text,
                    "--pose" => &mut pose,
                    _ => bail!("{USAGE}"),
                };
                if slot.replace(val).is_some() {
                    bail!("{USAGE}");
                }
            }
            Ok(Request::OpenDirect {
                user: user.ok_or_else(|| anyhow!("{USAGE}"))?,
                text: text.ok_or_else(|| anyhow!("{USAGE}"))?,
                pose,
            })
        }
        "redact" => {
            let (mut room, mut event, mut reason) = (None, None, None);
            while let Some(flag) = it.next() {
                let val = it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"))?;
                let slot = match flag.as_str() {
                    "--room" => &mut room,
                    "--event" => &mut event,
                    "--reason" => &mut reason,
                    _ => bail!("{USAGE}"),
                };
                if slot.replace(val).is_some() {
                    bail!("{USAGE}");
                }
            }
            Ok(Request::Redact {
                room: room.ok_or_else(|| anyhow!("{USAGE}"))?,
                event: event.ok_or_else(|| anyhow!("{USAGE}"))?,
                reason: reason.ok_or_else(|| anyhow!("{USAGE}"))?,
            })
        }
        "kick" => {
            let (mut room, mut user, mut reason) = (None, None, None);
            while let Some(flag) = it.next() {
                let val = it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"))?;
                let slot = match flag.as_str() {
                    "--room" => &mut room,
                    "--user" => &mut user,
                    "--reason" => &mut reason,
                    _ => bail!("{USAGE}"),
                };
                if slot.replace(val).is_some() {
                    bail!("{USAGE}");
                }
            }
            Ok(Request::Kick {
                room: room.ok_or_else(|| anyhow!("{USAGE}"))?,
                user: user.ok_or_else(|| anyhow!("{USAGE}"))?,
                reason: reason.ok_or_else(|| anyhow!("{USAGE}"))?,
            })
        }
        "poll-inbox" => {
            let _ = parse_poll_inbox_args(args)?;
            Ok(Request::PollInbox { conversation_id: None })
        }
        "status" => {
            if !args.is_empty() {
                bail!("{USAGE}");
            }
            Ok(Request::Status {})
        }
        _ => bail!("{USAGE}"),
    }
}

enum DirectFailure {
    Misconfigured(anyhow::Error),
    Unavailable(anyhow::Error),
}

fn run_direct(request: Request) -> std::result::Result<Answer, DirectFailure> {
    let load_config = || -> Result<(Config, RudpChat)> {
        let instance = Slug(required_env("EUREKA_INSTANCE")?);
        instance.validate_slug().map_err(|r| anyhow!("invalid EUREKA_INSTANCE: {r:?}"))?;
        let state_dir = PathBuf::from(required_env("STATE_DIRECTORY")?);
        let minds = setting("MIND_PERSONA_MINDS").map(|s| split_csv(&s)).unwrap_or_default();
        let operators = setting("MIND_PERSONA_OPERATOR").map(|s| split_csv(&s)).unwrap_or_default();
        let own_sender = setting("MIND_PERSONA_SELF_SENDER")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("@{}:gamecult.org", instance.0));
        let daily_cap = setting("MIND_CHAT_DAILY_CAP")
            .map(|v| v.parse::<u32>().map_err(|_| anyhow!("MIND_CHAT_DAILY_CAP must be an integer")))
            .transpose()?;
        let mod_rooms = setting("MIND_MOD_ROOMS").map(|s| split_csv(&s)).unwrap_or_default();
        let mod_audit_room = setting("MIND_MOD_AUDIT_ROOM")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let protected_users = setting("MIND_MOD_PROTECTED_USERS").map(|s| split_csv(&s)).unwrap_or_default();
        let daily_mod_cap = setting("MIND_MOD_DAILY_CAP")
            .map(|v| v.parse::<u32>().map_err(|_| anyhow!("MIND_MOD_DAILY_CAP must be an integer")))
            .transpose()?;
        let chat = open_rudp(&instance.0)?;
        Ok((
            Config {
                instance,
                state_dir,
                minds,
                operators,
                own_sender,
                daily_cap,
                mod_rooms,
                mod_audit_room,
                protected_users,
                daily_mod_cap,
            },
            chat,
        ))
    };
    let (config, chat) = load_config().map_err(DirectFailure::Misconfigured)?;
    let _instance_lock = acquire_instance_lock(&config.state_dir).map_err(DirectFailure::Unavailable)?;
    let mut engine = Engine::open(config, chat, now_ms()).map_err(DirectFailure::Unavailable)?;
    engine.handle(request, now_ms()).map_err(DirectFailure::Unavailable)
}

#[allow(clippy::disallowed_methods, reason = "the binary reads its own arguments")]
fn main() {
    restrict_umask();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return;
    }
    if args[0] == "gate" {
        if let Err(error) = run_gate(&args[1..]) {
            eprintln!("mind-chat: {error:#}");
            std::process::exit(2);
        }
        return;
    }

    let is_poll_inbox = args[0] == "poll-inbox";
    let hook_pre_invocation = if is_poll_inbox {
        match parse_poll_inbox_args(&args[1..]) {
            Ok(hook) => hook,
            Err(error) => {
                eprintln!("InvalidInput: {error:#}");
                std::process::exit(2);
            }
        }
    } else {
        false
    };

    let request = if hook_pre_invocation {
        let conversation_id = read_pre_invocation_conversation_id(std::io::stdin().lock());
        Request::PollInbox { conversation_id }
    } else {
        match parse_client_request(&args[0], &args[1..]) {
            Ok(req) => req,
            Err(error) => {
                eprintln!("InvalidInput: {error:#}");
                std::process::exit(2);
            }
        }
    };

    let answer = if let Some(socket) = setting("MIND_CHAT_SOCKET") {
        match call_socket(Path::new(&socket), &request) {
            Ok(ans) => ans,
            Err(error) => {
                eprintln!("Unavailable: {error:#}");
                std::process::exit(3);
            }
        }
    } else {
        match run_direct(request) {
            Ok(ans) => ans,
            Err(DirectFailure::Misconfigured(error)) => {
                eprintln!("Misconfigured: {error:#}");
                std::process::exit(2);
            }
            Err(DirectFailure::Unavailable(error)) => {
                eprintln!("Unavailable: {error:#}");
                std::process::exit(3);
            }
        }
    };

    if hook_pre_invocation {
        if answer.exit == 0 {
            match format_pre_invocation_stdout(&answer.stdout) {
                Ok(out) => println!("{out}"),
                Err(error) => {
                    eprintln!("Unavailable: {error:#}");
                    std::process::exit(3);
                }
            }
            return;
        }
        if !answer.stderr.is_empty() {
            eprintln!("{}", answer.stderr);
        } else if !answer.stdout.is_empty() {
            eprintln!("{}", answer.stdout);
        }
        std::process::exit(i32::from(answer.exit));
    }

    if !answer.stdout.is_empty() {
        println!("{}", answer.stdout);
    } else if is_poll_inbox && answer.exit == 0 {
        println!("none");
    }
    if !answer.stderr.is_empty() {
        eprintln!("{}", answer.stderr);
    }
    std::process::exit(i32::from(answer.exit));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parse_client_requests_covers_every_subcommand_and_rejection() {
        assert_eq!(parse_client_request("pending", &[]).unwrap(), Request::Pending { ack: false });
        assert_eq!(parse_client_request("pending", &s(&["--ack"])).unwrap(), Request::Pending { ack: true });
        assert!(parse_client_request("pending", &s(&["--ack", "--ack"])).is_err());
        assert!(parse_client_request("pending", &s(&["--bad"])).is_err());

        assert_eq!(parse_client_request("tail", &[]).unwrap(), Request::Tail { room: None });
        assert_eq!(
            parse_client_request("tail", &s(&["--room", "#r:x"])).unwrap(),
            Request::Tail { room: Some("#r:x".into()) }
        );
        assert!(parse_client_request("tail", &s(&["--room", "a", "--room", "b"])).is_err());

        assert_eq!(
            parse_client_request("say", &s(&["--room", "#r:x", "--text", "hi"])).unwrap(),
            Request::Say { room: "#r:x".into(), text: Some("hi".into()), resend: None, pose: None }
        );
        assert_eq!(
            parse_client_request("say", &s(&["--room", "#r:x", "--text", "hi", "--pose", "happy"])).unwrap(),
            Request::Say { room: "#r:x".into(), text: Some("hi".into()), resend: None, pose: Some("happy".into()) }
        );
        assert_eq!(
            parse_client_request("say", &s(&["--room", "#r:x", "--resend", "mc-1"])).unwrap(),
            Request::Say { room: "#r:x".into(), text: None, resend: Some("mc-1".into()), pose: None }
        );
        assert!(parse_client_request("say", &s(&["--room", "#r:x"])).is_err());
        assert!(parse_client_request("say", &s(&["--room", "#r:x", "--text", "hi", "--resend", "mc-1"])).is_err());
        assert!(parse_client_request("say", &s(&["--room", "#r:x", "--resend", "mc-1", "--pose", "happy"])).is_err());
        assert!(parse_client_request("say", &s(&["--room", "#r:x", "--text", "hi", "--pose", "a", "--pose", "b"])).is_err());

        assert_eq!(parse_client_request("ack", &s(&["--through", "42"])).unwrap(), Request::Ack { through: 42 });
        assert!(parse_client_request("ack", &s(&["--through", "nope"])).is_err());
        assert!(parse_client_request("ack", &[]).is_err());

        assert_eq!(
            parse_client_request("mark-read", &s(&["--room", "!r:x", "--event", "$e1", "--at", "99"])).unwrap(),
            Request::MarkRead { room: "!r:x".into(), event: "$e1".into(), at_unix_ms: 99 }
        );
        assert!(parse_client_request("mark-read", &s(&["--room", "!r:x", "--event", "$e1", "--at", "x"])).is_err());

        assert_eq!(
            parse_client_request("open-direct", &s(&["--user", "@u:x", "--text", "hello"])).unwrap(),
            Request::OpenDirect { user: "@u:x".into(), text: "hello".into(), pose: None }
        );
        assert_eq!(
            parse_client_request("open-direct", &s(&["--user", "@u:x", "--text", "hello", "--pose", "thinking"])).unwrap(),
            Request::OpenDirect { user: "@u:x".into(), text: "hello".into(), pose: Some("thinking".into()) }
        );
        assert!(parse_client_request("open-direct", &s(&["--user", "@u:x"])).is_err());
        assert!(parse_client_request("open-direct", &s(&["--user", "@u:x", "--text", "hello", "--pose", "a", "--pose", "b"])).is_err());

        assert_eq!(
            parse_client_request("redact", &s(&["--room", "#pub:x", "--event", "$e1", "--reason", "spam"])).unwrap(),
            Request::Redact { room: "#pub:x".into(), event: "$e1".into(), reason: "spam".into() }
        );
        assert!(parse_client_request("redact", &s(&["--room", "#pub:x", "--event", "$e1"])).is_err());
        assert!(parse_client_request("redact", &s(&["--room", "#pub:x", "--room", "#b:x", "--event", "$e1", "--reason", "spam"])).is_err());

        assert_eq!(
            parse_client_request("kick", &s(&["--room", "#pub:x", "--user", "@u:x", "--reason", "flood"])).unwrap(),
            Request::Kick { room: "#pub:x".into(), user: "@u:x".into(), reason: "flood".into() }
        );
        assert!(parse_client_request("kick", &s(&["--room", "#pub:x", "--user", "@u:x"])).is_err());
        assert!(parse_client_request("ban", &s(&["--room", "#pub:x", "--user", "@u:x", "--reason", "x"])).is_err());

        assert_eq!(parse_client_request("status", &[]).unwrap(), Request::Status {});
        assert!(parse_client_request("status", &s(&["extra"])).is_err());
        assert_eq!(
            parse_client_request("poll-inbox", &[]).unwrap(),
            Request::PollInbox { conversation_id: None }
        );
        assert!(!parse_poll_inbox_args(&[]).unwrap());
        assert!(parse_poll_inbox_args(&s(&["--hook", "pre-invocation"])).unwrap());
        assert!(parse_poll_inbox_args(&s(&["--hook", "pre-invocation", "--hook", "pre-invocation"])).is_err());
        assert!(parse_poll_inbox_args(&s(&["--hook", "other"])).is_err());
        assert!(parse_poll_inbox_args(&s(&["--hook"])).is_err());
        assert!(parse_poll_inbox_args(&s(&["extra"])).is_err());
        assert_eq!(
            read_pre_invocation_conversation_id(br#"{"conversationId":"cid-1","invocationNum":2}"#.as_slice()),
            Some("cid-1".into())
        );
        assert_eq!(
            read_pre_invocation_conversation_id(br#"{"conversationId":""}"#.as_slice()),
            None
        );
        assert_eq!(read_pre_invocation_conversation_id(b"not-json".as_slice()), None);
        let oversized = format!(
            "{{\"conversationId\":\"cid-big\",\"pad\":\"{}\"}}",
            "x".repeat((MAX_HOOK_STDIN_BYTES as usize) + 32)
        );
        assert_eq!(read_pre_invocation_conversation_id(oversized.as_bytes()), None);
        assert_eq!(format_pre_invocation_stdout("").unwrap(), "{}");
        assert!(format_pre_invocation_stdout("hi").unwrap().contains("injectSteps"));
        assert!(parse_client_request("unknown", &[]).is_err());
    }

    #[test]
    fn parse_gate_args_and_helpers() {
        assert_eq!(split_csv(" @a:x , , @b:x "), s(&["@a:x", "@b:x"]));
        assert_eq!(split_csv(" , "), Vec::<String>::new());
        assert!(now_ms() > 1_700_000_000_000);

        #[cfg(unix)]
        {
            restrict_umask();
            // SAFETY: restores the prior umask after observing restrict_umask().
            let prev = unsafe { libc::umask(0o022) };
            assert_eq!(prev, 0o077);
        }

        let no_env = |_: &str| None;
        let (cfg, sock) = parse_gate_args(
            &s(&[
                "--instance",
                "nibu",
                "--socket",
                "/tmp/g.sock",
                "--state-dir",
                "/tmp/st",
                "--minds",
                "@nibu:x,@eureka:x",
                "--operators",
                "@meta:x",
                "--own-sender",
                "@nibu:x",
                "--daily-cap",
                "12",
            ]),
            &no_env,
        )
        .unwrap();
        assert_eq!(cfg.instance.0, "nibu");
        assert_eq!(sock, PathBuf::from("/tmp/g.sock"));
        assert_eq!(cfg.state_dir, PathBuf::from("/tmp/st"));
        assert_eq!(cfg.minds, s(&["@nibu:x", "@eureka:x"]));
        assert_eq!(cfg.operators, s(&["@meta:x"]));
        assert_eq!(cfg.own_sender, "@nibu:x");
        assert_eq!(cfg.daily_cap, Some(12));

        let from_env = |k: &str| match k {
            "MIND_PERSONA_MINDS" => Some("@a:x,@b:x".into()),
            "MIND_PERSONA_OPERATOR" => Some("@op:x".into()),
            "MIND_PERSONA_SELF_SENDER" => Some("@a:x".into()),
            "MIND_CHAT_DAILY_CAP" => Some("5".into()),
            "MIND_MOD_ROOMS" => Some("#pub:x, #pub2:x".into()),
            "MIND_MOD_AUDIT_ROOM" => Some("#operator:x".into()),
            "MIND_MOD_PROTECTED_USERS" => Some("@prot:x".into()),
            "MIND_MOD_DAILY_CAP" => Some("20".into()),
            _ => None,
        };
        let (env_cfg, _) = parse_gate_args(
            &s(&["--instance", "a", "--socket", "/tmp/s", "--state-dir", "/tmp/d"]),
            &from_env,
        )
        .unwrap();
        assert_eq!(env_cfg.minds, s(&["@a:x", "@b:x"]));
        assert_eq!(env_cfg.operators, s(&["@op:x"]));
        assert_eq!(env_cfg.own_sender, "@a:x");
        assert_eq!(env_cfg.daily_cap, Some(5));
        assert_eq!(env_cfg.mod_rooms, s(&["#pub:x", "#pub2:x"]));
        assert_eq!(env_cfg.mod_audit_room.as_deref(), Some("#operator:x"));
        assert_eq!(env_cfg.protected_users, s(&["@prot:x"]));
        assert_eq!(env_cfg.daily_mod_cap, Some(20));

        assert!(parse_gate_args(&s(&["--instance", "nibu", "--socket", "/s", "--state-dir", "/d", "--own-sender", "@a", "--daily-cap", "bad"]), &no_env).is_err());
        assert!(parse_gate_args(&s(&["--socket", "/s", "--state-dir", "/d", "--own-sender", "@a"]), &no_env).is_err());
        assert!(parse_gate_args(&s(&["--instance", "nibu", "--state-dir", "/d", "--own-sender", "@a"]), &no_env).is_err());
        assert!(parse_gate_args(&s(&["--instance", "nibu", "--socket", "/s", "--own-sender", "@a"]), &no_env).is_err());
        assert!(parse_gate_args(&s(&["--instance", "nibu", "--socket", "/s", "--state-dir", "/d"]), &no_env).is_err());
    }
}
