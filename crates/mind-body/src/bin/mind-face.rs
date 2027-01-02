//! `mind-face`: persistent, sandboxed Face (`agy`) Persona host driver.
//!
//! Runs outside `bwrap`, holding `BIFROST_CHAT_KEY_FILE` and `BIFROST_CHAT_ENDPOINT`
//! on the host, binding a `0600` Unix `mind-chat` gate socket for the sandbox,
//! checking `<CONTROL_ROOT>/<instance>/control.cc` via `instance_brake_released`
//! (so `swarm.cc` can remain held), and driving host flush-and-clear cycles.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(unix))]
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use eureka_pipeline::Slug;
use eureka_state::HuginnClient;
use mind_body::chat_gate::Config as GateConfig;
use mind_body::chat_rudp::{RudpChat, connection_id};
use mind_body::face_session::{
    BrakeCheck, BwrapSpawner, Config, DEFAULT_CONTINUOUS_COOLDOWN_S,
    DEFAULT_CONTINUOUS_DAILY_TURN_CAP, DEFAULT_DAILY_TURN_CAP, DEFAULT_FLUSH_CEILING,
    DEFAULT_IDLE_FLUSH_S, DEFAULT_MAX_FLUSH_FAILURES, DEFAULT_MOD_BATCH_SIZE,
    DEFAULT_MOD_BATCH_WINDOW_S, DEFAULT_MOD_DAILY_CAP, DEFAULT_MOD_DAILY_TURN_CAP,
    DEFAULT_MODEL, DEFAULT_POLL_S, DEFAULT_TURN_IDLE_TIMEOUT_S, DEFAULT_TURN_MAX_TIMEOUT_S,
    FileSeedSource, HuginnSeedSource, Mode, Outcome, SANDBOX_MOD_PATH, SANDBOX_PATH,
    SystemBrakeCheck, SystemClock, serve_and_run, validate_socket_dir,
};
use mind_body::queue::HuginnMind;

const CHAT_TIMEOUT: Duration = Duration::from_secs(20);
const HUGINN_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_DURATION_S: u64 = 86_400 * 365;
const DEFAULT_HUGINN_BIN: &str = "/opt/gamecult/huginn/current/huginn";
const DEFAULT_MIND_CHAT_BIN: &str = "/opt/gamecult/huginn/current/mind-chat";

const USAGE: &str = "\
usage:
  mind-face [--mode <persona|mod>] [--instance <slug>] [--endpoint <rudp://ip:port>]
    [--state-dir <dir>] [--socket <path>] [--minds <csv>] [--operators <csv>] [--self-sender <mxid>]
    [--model <slug>] [--oauth-file <path>] [--flush-ceiling <tokens>] [--idle-flush-s <secs>]
    [--daily-turns <cap>] [--daily-cap <cap>] [--continuous] [--continuous-cooldown-s <secs>]
    [--poll-s <secs>] [--turn-idle-timeout-s <secs>] [--turn-max-timeout-s <secs>]
    [--mod-rooms <csv>] [--mod-audit-room <room>] [--mod-protected-users <csv>]
    [--mod-prompt-file <path>] [--mod-batch-window-s <secs>] [--mod-batch-size <n>]
    [--mod-daily-cap <cap>] [--mind-chat-bin <path>]";

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::Release);
}

#[cfg(unix)]
fn install_signal_handlers() {
    // SAFETY: handle_stop_signal only performs an async-signal-safe AtomicBool::store.
    unsafe {
        libc::signal(libc::SIGTERM, handle_stop_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handle_stop_signal as *const () as libc::sighandler_t);
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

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
fn env_setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedSettings {
    driver: Config,
    gate: GateConfig,
    huginn_addr: Option<SocketAddr>,
    huginn_bin: PathBuf,
    bwrap_bin: PathBuf,
    chat_endpoint: SocketAddr,
    chat_key_file: PathBuf,
}

fn parse_u64_flag(name: &str, raw: &str) -> Result<u64> {
    raw.parse::<u64>()
        .map_err(|_| anyhow!("{name} must be an unsigned integer"))
}

fn parse_usize_flag(name: &str, raw: &str) -> Result<usize> {
    raw.parse::<usize>()
        .map_err(|_| anyhow!("{name} must be an unsigned integer"))
}

fn parse_u32_flag(name: &str, raw: &str) -> Result<u32> {
    raw.parse::<u32>()
        .map_err(|_| anyhow!("{name} must be an unsigned integer"))
}

fn parse_bool_env(name: &str, raw: &str) -> Result<bool> {
    match raw {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        other => bail!("{name} must be 1, true, 0, or false (got {other:?})"),
    }
}

fn parse_mode(raw: &str) -> Result<Mode> {
    match raw {
        "persona" => Ok(Mode::Persona),
        "mod" => Ok(Mode::Mod),
        other => bail!("invalid mode {other:?}; expected persona or mod"),
    }
}

fn parse_rudp_addr(name: &str, raw: &str) -> Result<SocketAddr> {
    raw.strip_prefix("rudp://")
        .and_then(|addr| addr.parse::<SocketAddr>().ok())
        .ok_or_else(|| anyhow!("{name} is not rudp://<ip>:<port>"))
}

fn parse_args_and_env(
    args: &[String],
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<ParsedSettings> {
    let mut mode: Option<Mode> = None;
    let mut instance: Option<String> = None;
    let mut endpoint: Option<String> = None;
    let mut state_dir: Option<PathBuf> = None;
    let mut socket: Option<PathBuf> = None;
    let mut minds: Option<Vec<String>> = None;
    let mut operators: Option<Vec<String>> = None;
    let mut own_sender: Option<String> = None;
    let mut model: Option<String> = None;
    let mut oauth_file: Option<PathBuf> = None;
    let mut flush_ceiling: Option<u64> = None;
    let mut idle_flush_s: Option<u64> = None;
    let mut daily_turns: Option<u32> = None;
    let mut daily_cap: Option<u32> = None;
    let mut continuous: Option<bool> = None;
    let mut continuous_cooldown_s: Option<u64> = None;
    let mut poll_s: Option<u64> = None;
    let mut turn_idle_timeout_s: Option<u64> = None;
    let mut turn_max_timeout_s: Option<u64> = None;
    let mut huginn_bin: Option<PathBuf> = None;
    let mut bwrap_bin: Option<PathBuf> = None;
    let mut agy_bin: Option<String> = None;
    let mut mod_rooms: Option<Vec<String>> = None;
    let mut mod_audit_room: Option<String> = None;
    let mut mod_protected_users: Option<Vec<String>> = None;
    let mut mod_prompt_file: Option<PathBuf> = None;
    let mut mod_batch_window_s: Option<u64> = None;
    let mut mod_batch_size: Option<usize> = None;
    let mut mod_daily_cap: Option<u32> = None;
    let mut mind_chat_bin: Option<PathBuf> = None;

    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut next_val = || it.next().cloned().ok_or_else(|| anyhow!("{USAGE}"));
        match flag.as_str() {
            "--mode" => {
                let parsed = parse_mode(&next_val()?)?;
                if mode.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--instance" => {
                if instance.replace(next_val()?).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--endpoint" => {
                if endpoint.replace(next_val()?).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--state-dir" => {
                if state_dir.replace(PathBuf::from(next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--socket" => {
                if socket.replace(PathBuf::from(next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--minds" => {
                if minds.replace(split_csv(&next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--operators" | "--operator" => {
                if operators.replace(split_csv(&next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--self-sender" => {
                if own_sender.replace(next_val()?).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--model" => {
                if model.replace(next_val()?).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--oauth-file" => {
                if oauth_file.replace(PathBuf::from(next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--flush-ceiling" => {
                let parsed = parse_u64_flag("--flush-ceiling", &next_val()?)?;
                if flush_ceiling.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--idle-flush-s" => {
                let parsed = parse_u64_flag("--idle-flush-s", &next_val()?)?;
                if idle_flush_s.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--daily-turns" => {
                let parsed = parse_u32_flag("--daily-turns", &next_val()?)?;
                if daily_turns.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--daily-cap" => {
                let parsed = parse_u32_flag("--daily-cap", &next_val()?)?;
                if daily_cap.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--continuous" => {
                if continuous.replace(true).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--continuous-cooldown-s" => {
                let parsed = parse_u64_flag("--continuous-cooldown-s", &next_val()?)?;
                if continuous_cooldown_s.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--poll-s" => {
                let parsed = parse_u64_flag("--poll-s", &next_val()?)?;
                if poll_s.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--turn-idle-timeout-s" => {
                let parsed = parse_u64_flag("--turn-idle-timeout-s", &next_val()?)?;
                if turn_idle_timeout_s.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--turn-max-timeout-s" => {
                let parsed = parse_u64_flag("--turn-max-timeout-s", &next_val()?)?;
                if turn_max_timeout_s.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--huginn-bin" => {
                if huginn_bin.replace(PathBuf::from(next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--bwrap-bin" => {
                if bwrap_bin.replace(PathBuf::from(next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--agy-bin" => {
                if agy_bin.replace(next_val()?).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mod-rooms" => {
                if mod_rooms.replace(split_csv(&next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mod-audit-room" => {
                if mod_audit_room.replace(next_val()?).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mod-protected-users" => {
                if mod_protected_users.replace(split_csv(&next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mod-prompt-file" => {
                if mod_prompt_file.replace(PathBuf::from(next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mod-batch-window-s" => {
                let parsed = parse_u64_flag("--mod-batch-window-s", &next_val()?)?;
                if mod_batch_window_s.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mod-batch-size" => {
                let parsed = parse_usize_flag("--mod-batch-size", &next_val()?)?;
                if mod_batch_size.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mod-daily-cap" => {
                let parsed = parse_u32_flag("--mod-daily-cap", &next_val()?)?;
                if mod_daily_cap.replace(parsed).is_some() {
                    bail!("{USAGE}");
                }
            }
            "--mind-chat-bin" => {
                if mind_chat_bin.replace(PathBuf::from(next_val()?)).is_some() {
                    bail!("{USAGE}");
                }
            }
            _ => bail!("{USAGE}"),
        }
    }

    let mode = match mode {
        Some(m) => m,
        None => lookup("MIND_FACE_MODE")
            .map(|v| parse_mode(&v))
            .transpose()?
            .unwrap_or(Mode::Persona),
    };

    let instance_raw = instance
        .or_else(|| lookup("EUREKA_INSTANCE"))
        .ok_or_else(|| anyhow!("EUREKA_INSTANCE or --instance is required"))?;
    let instance = Slug(instance_raw);
    instance
        .validate_slug()
        .map_err(|r| anyhow!("invalid instance slug: {r:?}"))?;

    let (huginn_endpoint, huginn_addr, huginn_session) = match mode {
        Mode::Persona => {
            let ep = endpoint
                .or_else(|| lookup("HUGINN_ENDPOINT"))
                .ok_or_else(|| anyhow!("HUGINN_ENDPOINT or --endpoint is required"))?;
            let addr = parse_rudp_addr("HUGINN_ENDPOINT", &ep)?;
            let session = lookup("HUGINN_SESSION")
                .unwrap_or_else(|| format!("{}-face", instance.0));
            (Some(ep), Some(addr), Some(session))
        }
        Mode::Mod => (None, None, None),
    };

    let state_dir = state_dir
        .or_else(|| lookup("STATE_DIRECTORY").map(PathBuf::from))
        .ok_or_else(|| anyhow!("STATE_DIRECTORY or --state-dir is required"))?;

    let socket_path = socket
        .or_else(|| lookup("MIND_CHAT_SOCKET").map(PathBuf::from))
        .unwrap_or_else(|| {
            lookup("RUNTIME_DIRECTORY")
                .map(PathBuf::from)
                .unwrap_or_else(|| state_dir.clone())
                .join("mind-chat")
                .join("gate.sock")
        });
    let _socket_dir = socket_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("chat gate socket path must have a parent directory"))?;
    validate_socket_dir(&socket_path, &state_dir)?;

    let minds = minds
        .or_else(|| lookup("MIND_PERSONA_MINDS").map(|s| split_csv(&s)))
        .unwrap_or_default();
    let operators = operators
        .or_else(|| lookup("MIND_PERSONA_OPERATOR").map(|s| split_csv(&s)))
        .unwrap_or_default();
    let own_sender = own_sender
        .or_else(|| lookup("MIND_PERSONA_SELF_SENDER"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("@{}:gamecult.org", instance.0));

    let model = model
        .or_else(|| lookup("MIND_FACE_MODEL"))
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let oauth_file = oauth_file.or_else(|| lookup("MIND_FACE_OAUTH_FILE").map(PathBuf::from));
    let (forge_token_file, forge_user) = match mode {
        Mode::Persona => (
            lookup("MIND_FACE_FORGE_TOKEN_FILE")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            lookup("MIND_FACE_FORGE_USER").filter(|s| !s.is_empty()),
        ),
        Mode::Mod => {
            if lookup("MIND_FACE_FORGE_TOKEN_FILE").is_some_and(|s| !s.is_empty()) {
                bail!("MIND_FACE_FORGE_TOKEN_FILE is not allowed in mod mode");
            }
            if lookup("MIND_FACE_FORGE_USER").is_some_and(|s| !s.is_empty()) {
                bail!("MIND_FACE_FORGE_USER is not allowed in mod mode");
            }
            (None, None)
        }
    };

    let flush_ceiling = match flush_ceiling {
        Some(v) => v,
        None => lookup("MIND_FACE_FLUSH_CEILING")
            .map(|v| parse_u64_flag("MIND_FACE_FLUSH_CEILING", &v))
            .transpose()?
            .unwrap_or(DEFAULT_FLUSH_CEILING),
    };
    let idle_flush_s = match idle_flush_s {
        Some(v) => v,
        None => lookup("MIND_FACE_IDLE_FLUSH_S")
            .map(|v| parse_u64_flag("MIND_FACE_IDLE_FLUSH_S", &v))
            .transpose()?
            .unwrap_or(DEFAULT_IDLE_FLUSH_S),
    };
    let continuous = match continuous {
        Some(v) => v,
        None => lookup("MIND_FACE_CONTINUOUS")
            .map(|v| parse_bool_env("MIND_FACE_CONTINUOUS", &v))
            .transpose()?
            .unwrap_or(false),
    };
    let continuous_cooldown_s = match continuous_cooldown_s {
        Some(v) => v,
        None => lookup("MIND_FACE_CONTINUOUS_COOLDOWN_S")
            .map(|v| parse_u64_flag("MIND_FACE_CONTINUOUS_COOLDOWN_S", &v))
            .transpose()?
            .unwrap_or(DEFAULT_CONTINUOUS_COOLDOWN_S),
    };
    let default_daily_turns = match mode {
        Mode::Persona if continuous => DEFAULT_CONTINUOUS_DAILY_TURN_CAP,
        Mode::Persona => DEFAULT_DAILY_TURN_CAP,
        Mode::Mod => DEFAULT_MOD_DAILY_TURN_CAP,
    };
    let daily_turn_cap = match daily_turns {
        Some(v) => v,
        None => lookup("MIND_FACE_DAILY_TURNS")
            .map(|v| parse_u32_flag("MIND_FACE_DAILY_TURNS", &v))
            .transpose()?
            .unwrap_or(default_daily_turns),
    };
    let daily_cap = match daily_cap {
        Some(v) => Some(v),
        None => match lookup("MIND_CHAT_DAILY_CAP")
            .map(|v| parse_u32_flag("MIND_CHAT_DAILY_CAP", &v))
            .transpose()?
        {
            Some(v) => Some(v),
            None if mode == Mode::Mod => Some(DEFAULT_MOD_DAILY_CAP),
            None => None,
        },
    };
    let poll_s = match poll_s {
        Some(v) => v,
        None => lookup("MIND_FACE_POLL_S")
            .map(|v| parse_u64_flag("MIND_FACE_POLL_S", &v))
            .transpose()?
            .unwrap_or(DEFAULT_POLL_S),
    };
    let turn_idle_timeout_s = match turn_idle_timeout_s {
        Some(v) => v,
        None => lookup("MIND_FACE_TURN_IDLE_TIMEOUT_S")
            .map(|v| parse_u64_flag("MIND_FACE_TURN_IDLE_TIMEOUT_S", &v))
            .transpose()?
            .unwrap_or(DEFAULT_TURN_IDLE_TIMEOUT_S),
    };
    let turn_max_timeout_s = match turn_max_timeout_s {
        Some(v) => v,
        None => lookup("MIND_FACE_TURN_MAX_TIMEOUT_S")
            .map(|v| parse_u64_flag("MIND_FACE_TURN_MAX_TIMEOUT_S", &v))
            .transpose()?
            .unwrap_or(DEFAULT_TURN_MAX_TIMEOUT_S),
    };
    let max_flush_failures = lookup("MIND_FACE_MAX_FLUSH_FAILURES")
        .map(|v| parse_u32_flag("MIND_FACE_MAX_FLUSH_FAILURES", &v))
        .transpose()?
        .unwrap_or(DEFAULT_MAX_FLUSH_FAILURES);

    let chat_endpoint_raw = lookup("BIFROST_CHAT_ENDPOINT")
        .ok_or_else(|| anyhow!("BIFROST_CHAT_ENDPOINT is not set"))?;
    let chat_endpoint = parse_rudp_addr("BIFROST_CHAT_ENDPOINT", &chat_endpoint_raw)?;
    let chat_key_file = lookup("BIFROST_CHAT_KEY_FILE")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("BIFROST_CHAT_KEY_FILE is not set"))?;

    let mod_rooms = mod_rooms
        .or_else(|| lookup("MIND_MOD_ROOMS").map(|s| split_csv(&s)))
        .unwrap_or_default();
    let mod_audit_room = mod_audit_room
        .or_else(|| lookup("MIND_MOD_AUDIT_ROOM"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let protected_users = mod_protected_users
        .or_else(|| lookup("MIND_MOD_PROTECTED_USERS").map(|s| split_csv(&s)))
        .unwrap_or_default();
    let mod_prompt_file = mod_prompt_file.or_else(|| lookup("MIND_MOD_PROMPT_FILE").map(PathBuf::from));
    let mod_batch_window_s = match mod_batch_window_s {
        Some(v) => v,
        None => lookup("MIND_MOD_BATCH_WINDOW_S")
            .map(|v| parse_u64_flag("MIND_MOD_BATCH_WINDOW_S", &v))
            .transpose()?
            .unwrap_or(DEFAULT_MOD_BATCH_WINDOW_S),
    };
    let mod_batch_size = match mod_batch_size {
        Some(v) => v,
        None => lookup("MIND_MOD_BATCH_SIZE")
            .map(|v| parse_usize_flag("MIND_MOD_BATCH_SIZE", &v))
            .transpose()?
            .unwrap_or(DEFAULT_MOD_BATCH_SIZE),
    };
    let daily_mod_cap = match mod_daily_cap {
        Some(v) => Some(v),
        None => match lookup("MIND_MOD_DAILY_CAP")
            .map(|v| parse_u32_flag("MIND_MOD_DAILY_CAP", &v))
            .transpose()?
        {
            Some(v) => Some(v),
            None if mode == Mode::Mod => Some(DEFAULT_MOD_DAILY_CAP),
            None => None,
        },
    };
    let mind_chat_bin = mind_chat_bin
        .or_else(|| lookup("MIND_FACE_MIND_CHAT_BIN").map(PathBuf::from))
        .or_else(|| (mode == Mode::Mod).then(|| PathBuf::from(DEFAULT_MIND_CHAT_BIN)));

    if mode == Mode::Mod {
        if continuous {
            bail!("--continuous / MIND_FACE_CONTINUOUS is not allowed in mod mode");
        }
        if mod_rooms.is_empty() {
            bail!("--mod-rooms or MIND_MOD_ROOMS must be non-empty in mod mode");
        }
        if mod_prompt_file.is_none() {
            bail!("--mod-prompt-file or MIND_MOD_PROMPT_FILE is required in mod mode");
        }
        if mod_batch_window_s == 0 {
            bail!("--mod-batch-window-s must be greater than 0");
        }
        if mod_batch_size == 0 {
            bail!("--mod-batch-size must be greater than 0");
        }
        if let Some(ref audit) = mod_audit_room
            && mod_rooms.iter().any(|r| r.eq_ignore_ascii_case(audit))
        {
            bail!("mod audit room {audit} must not overlap --mod-rooms / MIND_MOD_ROOMS");
        }
    }

    if continuous && continuous_cooldown_s == 0 {
        bail!("--continuous-cooldown-s must be greater than 0");
    }
    if continuous_cooldown_s > MAX_DURATION_S {
        bail!("--continuous-cooldown-s must be <= {MAX_DURATION_S}");
    }
    if poll_s == 0 {
        bail!("--poll-s / MIND_FACE_POLL_S must be greater than 0");
    }
    if poll_s > MAX_DURATION_S {
        bail!("--poll-s / MIND_FACE_POLL_S must be <= {MAX_DURATION_S}");
    }
    if turn_idle_timeout_s == 0 {
        bail!("--turn-idle-timeout-s must be greater than 0");
    }
    if turn_idle_timeout_s > MAX_DURATION_S {
        bail!("--turn-idle-timeout-s / MIND_FACE_TURN_IDLE_TIMEOUT_S must be <= {MAX_DURATION_S}");
    }
    if turn_max_timeout_s < turn_idle_timeout_s {
        bail!("--turn-max-timeout-s must be >= --turn-idle-timeout-s");
    }
    if turn_max_timeout_s > MAX_DURATION_S {
        bail!("--turn-max-timeout-s / MIND_FACE_TURN_MAX_TIMEOUT_S must be <= {MAX_DURATION_S}");
    }

    let huginn_bin = huginn_bin
        .or_else(|| lookup("MIND_FACE_HUGINN_BIN").map(PathBuf::from))
        .unwrap_or_else(|| {
            let preferred = Path::new(DEFAULT_HUGINN_BIN);
            if preferred.exists() {
                preferred.to_path_buf()
            } else {
                PathBuf::from("huginn")
            }
        });
    let bwrap_bin = bwrap_bin
        .or_else(|| lookup("MIND_FACE_BWRAP_BIN").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/usr/bin/bwrap"));
    let agy_program = agy_bin
        .or_else(|| lookup("MIND_FACE_AGY_BIN"))
        .unwrap_or_else(|| "agy".to_string());
    let path_env = match mode {
        Mode::Persona => lookup("PATH")
            .map(|host| format!("{SANDBOX_PATH}:{host}"))
            .unwrap_or_else(|| SANDBOX_PATH.to_string()),
        Mode::Mod => SANDBOX_MOD_PATH.to_string(),
    };
    let telemetry_file = match mode {
        Mode::Persona => lookup("MIND_FACE_TELEMETRY_FILE")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        Mode::Mod => None,
    };
    let telemetry_dir = match mode {
        Mode::Mod => lookup("MIND_MOD_TELEMETRY_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        Mode::Persona => None,
    };

    Ok(ParsedSettings {
        driver: Config {
            mode,
            instance: instance.clone(),
            state_dir: state_dir.clone(),
            socket_path,
            huginn_endpoint,
            huginn_session,
            mind_chat_bin,
            mod_rooms: mod_rooms.clone(),
            mod_prompt_file,
            mod_batch_window_s,
            mod_batch_size,
            model,
            oauth_file,
            forge_token_file,
            forge_user,
            flush_ceiling,
            idle_flush_s,
            daily_turn_cap,
            continuous,
            continuous_cooldown_s,
            poll_s,
            turn_idle_timeout_s,
            turn_max_timeout_s,
            max_flush_failures,
            agy_program,
            path_env,
            telemetry_file,
            telemetry_dir,
        },
        gate: GateConfig {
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
        huginn_addr,
        huginn_bin,
        bwrap_bin,
        chat_endpoint,
        chat_key_file,
    })
}

fn open_rudp(settings: &ParsedSettings) -> Result<RudpChat> {
    let key_text = std::fs::read_to_string(&settings.chat_key_file).with_context(|| {
        format!(
            "failed to read BIFROST_CHAT_KEY_FILE {}",
            settings.chat_key_file.display()
        )
    })?;
    let conn_id = connection_id(&key_text);
    Ok(
        RudpChat::new(settings.chat_endpoint, conn_id, &settings.gate.instance.0, CHAT_TIMEOUT)
            .with_reply_link(true),
    )
}

fn run_binary(settings: ParsedSettings) -> Result<Outcome> {
    let brake = SystemBrakeCheck;
    if let Err(reason) = brake.check(&settings.driver.instance) {
        return Ok(Outcome::Dead(reason));
    }
    let chat = open_rudp(&settings)?;
    let spawner = BwrapSpawner::new(&settings.bwrap_bin);
    let clock = SystemClock;

    match settings.driver.mode {
        Mode::Persona => {
            let huginn_addr = settings
                .huginn_addr
                .ok_or_else(|| anyhow!("HUGINN_ENDPOINT is required in persona mode"))?;
            let huginn_endpoint = settings
                .driver
                .huginn_endpoint
                .as_deref()
                .ok_or_else(|| anyhow!("HUGINN_ENDPOINT is required in persona mode"))?;
            let client = HuginnClient::new(
                huginn_addr,
                settings.driver.instance.clone(),
                HUGINN_TIMEOUT,
            );
            let mind = HuginnMind::new(client);
            let seed = HuginnSeedSource::new(
                &settings.huginn_bin,
                huginn_endpoint,
                &settings.driver.path_env,
            );
            serve_and_run(
                &settings.driver,
                settings.gate,
                chat,
                Some(&mind),
                &brake,
                &seed,
                &spawner,
                &clock,
                &STOP,
            )
        }
        Mode::Mod => {
            let prompt_file = settings
                .driver
                .mod_prompt_file
                .clone()
                .ok_or_else(|| anyhow!("mod_prompt_file is required in mod mode"))?;
            let seed = FileSeedSource(prompt_file);
            serve_and_run(
                &settings.driver,
                settings.gate,
                chat,
                None,
                &brake,
                &seed,
                &spawner,
                &clock,
                &STOP,
            )
        }
    }
}

#[allow(clippy::disallowed_methods, reason = "the binary reads its own arguments")]
fn main() {
    restrict_umask();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help")) {
        println!("{USAGE}");
        return;
    }

    let settings = match parse_args_and_env(&args, &env_setting) {
        Ok(settings) => settings,
        Err(err) => {
            eprintln!("Misconfigured: {err:#}");
            std::process::exit(2);
        }
    };

    install_signal_handlers();

    match run_binary(settings) {
        Ok(outcome) => {
            println!("{outcome}");
        }
        Err(err) => {
            eprintln!("mind-face: {err:#}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_env(key: &str) -> Option<String> {
        match key {
            "EUREKA_INSTANCE" => Some("nibu".into()),
            "HUGINN_ENDPOINT" => Some("rudp://10.77.0.1:18878".into()),
            "STATE_DIRECTORY" => Some("/var/lib/mind-persona-nibu".into()),
            "RUNTIME_DIRECTORY" => Some("/run/mind-persona-nibu".into()),
            "BIFROST_CHAT_ENDPOINT" => Some("rudp://127.0.0.1:17884".into()),
            "BIFROST_CHAT_KEY_FILE" => Some("/run/credentials/chat-key".into()),
            "MIND_PERSONA_MINDS" => Some("@nibu:gamecult.org,@eureka:gamecult.org".into()),
            "MIND_PERSONA_OPERATOR" => Some("@meta:gamecult.org".into()),
            "MIND_PERSONA_SELF_SENDER" => Some("@nibu:gamecult.org".into()),
            _ => None,
        }
    }

    #[test]
    fn parses_defaults_and_helium_model_without_legacy_model_var() {
        let parsed = parse_args_and_env(&[], &base_env).unwrap();
        assert_eq!(parsed.driver.instance.0, "nibu");
        assert_eq!(parsed.driver.model, DEFAULT_MODEL);
        assert_eq!(parsed.driver.forge_token_file, None);
        assert_eq!(parsed.driver.forge_user, None);
        assert_eq!(parsed.driver.flush_ceiling, DEFAULT_FLUSH_CEILING);
        assert_eq!(parsed.driver.idle_flush_s, DEFAULT_IDLE_FLUSH_S);
        assert_eq!(parsed.driver.daily_turn_cap, DEFAULT_DAILY_TURN_CAP);
        assert!(!parsed.driver.continuous);
        assert_eq!(
            parsed.driver.continuous_cooldown_s,
            DEFAULT_CONTINUOUS_COOLDOWN_S
        );
        assert_eq!(parsed.driver.poll_s, DEFAULT_POLL_S);
        assert_eq!(
            parsed.driver.turn_idle_timeout_s,
            DEFAULT_TURN_IDLE_TIMEOUT_S
        );
        assert_eq!(parsed.driver.turn_max_timeout_s, DEFAULT_TURN_MAX_TIMEOUT_S);
        assert_eq!(parsed.driver.telemetry_file, None);
        assert_eq!(parsed.driver.telemetry_dir, None);
        assert_eq!(
            parsed.driver.socket_path,
            PathBuf::from("/run/mind-persona-nibu/mind-chat/gate.sock")
        );
        assert_eq!(parsed.gate.daily_cap, None);
    }

    #[test]
    fn telemetry_env_wiring_is_mode_scoped() {
        let persona_env = |key: &str| match key {
            "MIND_FACE_TELEMETRY_FILE" => Some("/run/mind-telemetry/nibu/status.json".into()),
            "MIND_MOD_TELEMETRY_DIR" => Some("/run/mind-telemetry".into()),
            other => base_env(other),
        };
        let persona = parse_args_and_env(&[], &persona_env).unwrap();
        assert_eq!(
            persona.driver.telemetry_file,
            Some(PathBuf::from("/run/mind-telemetry/nibu/status.json"))
        );
        assert_eq!(persona.driver.telemetry_dir, None);

        let empty_persona_env = |key: &str| match key {
            "MIND_FACE_TELEMETRY_FILE" => Some(String::new()),
            other => base_env(other),
        };
        assert_eq!(
            parse_args_and_env(&[], &empty_persona_env)
                .unwrap()
                .driver
                .telemetry_file,
            None
        );

        let mod_env = |key: &str| match key {
            "EUREKA_INSTANCE" => Some("void".into()),
            "MIND_FACE_MODE" => Some("mod".into()),
            "MIND_MOD_ROOMS" => Some("#public:gamecult.org".into()),
            "MIND_MOD_PROMPT_FILE" => Some("/etc/gamecult/void-mod.md".into()),
            "MIND_FACE_TELEMETRY_FILE" => Some("/run/mind-telemetry/void/status.json".into()),
            "MIND_MOD_TELEMETRY_DIR" => Some("/run/mind-telemetry".into()),
            other => base_env(other),
        };
        let mod_parsed = parse_args_and_env(&[], &mod_env).unwrap();
        assert_eq!(mod_parsed.driver.telemetry_file, None);
        assert_eq!(
            mod_parsed.driver.telemetry_dir,
            Some(PathBuf::from("/run/mind-telemetry"))
        );

        let empty_mod_env = |key: &str| match key {
            "MIND_MOD_TELEMETRY_DIR" => Some(String::new()),
            other => mod_env(other),
        };
        assert_eq!(
            parse_args_and_env(&[], &empty_mod_env)
                .unwrap()
                .driver
                .telemetry_dir,
            None
        );
    }

    #[test]
    fn env_and_cli_overrides_apply_and_reject_invalid_inputs() {
        let custom_env = |key: &str| match key {
            "MIND_FACE_MODEL" => Some("gemini-helium-high".into()),
            "MIND_FACE_OAUTH_FILE" => Some("/run/cred/agy-oauth".into()),
            "MIND_FACE_FORGE_TOKEN_FILE" => Some("/run/cred/forge-token".into()),
            "MIND_FACE_FORGE_USER" => Some("nibu-face".into()),
            "MIND_FACE_FLUSH_CEILING" => Some("150000".into()),
            "MIND_FACE_IDLE_FLUSH_S" => Some("3600".into()),
            "MIND_FACE_DAILY_TURNS" => Some("45".into()),
            "MIND_CHAT_DAILY_CAP" => Some("20".into()),
            "MIND_FACE_POLL_S" => Some("2".into()),
            "MIND_FACE_TURN_IDLE_TIMEOUT_S" => Some("120".into()),
            "MIND_FACE_TURN_MAX_TIMEOUT_S" => Some("900".into()),
            "MIND_FACE_CONTINUOUS" => Some("true".into()),
            "MIND_FACE_CONTINUOUS_COOLDOWN_S" => Some("15".into()),
            "MIND_CHAT_SOCKET" => Some("/tmp/custom/gate.sock".into()),
            other => base_env(other),
        };
        let parsed = parse_args_and_env(&[], &custom_env).unwrap();
        assert_eq!(parsed.driver.model, "gemini-helium-high");
        assert_eq!(
            parsed.driver.oauth_file,
            Some(PathBuf::from("/run/cred/agy-oauth"))
        );
        assert_eq!(
            parsed.driver.forge_token_file,
            Some(PathBuf::from("/run/cred/forge-token"))
        );
        assert_eq!(parsed.driver.forge_user.as_deref(), Some("nibu-face"));
        assert_eq!(parsed.driver.flush_ceiling, 150_000);
        assert_eq!(parsed.driver.idle_flush_s, 3_600);
        assert_eq!(parsed.driver.daily_turn_cap, 45);
        assert_eq!(parsed.gate.daily_cap, Some(20));
        assert!(parsed.driver.continuous);
        assert_eq!(parsed.driver.continuous_cooldown_s, 15);
        assert_eq!(parsed.driver.poll_s, 2);
        assert_eq!(parsed.driver.turn_idle_timeout_s, 120);
        assert_eq!(parsed.driver.turn_max_timeout_s, 900);
        assert_eq!(parsed.driver.socket_path, PathBuf::from("/tmp/custom/gate.sock"));

        // CLI overrides win over env.
        let cli_args = vec![
            "--model".into(),
            "gemini-helium-low".into(),
            "--daily-turns".into(),
            "10".into(),
        ];
        let over = parse_args_and_env(&cli_args, &custom_env).unwrap();
        assert_eq!(over.driver.model, "gemini-helium-low");
        assert_eq!(over.driver.daily_turn_cap, 10);

        // Missing BIFROST_CHAT_KEY_FILE fails loudly.
        let no_key = |key: &str| if key == "BIFROST_CHAT_KEY_FILE" { None } else { base_env(key) };
        assert!(parse_args_and_env(&[], &no_key).is_err());

        // Unknown flag or non-numeric ceiling fails loudly.
        assert!(parse_args_and_env(&["--nope".into()], &base_env).is_err());
        assert!(
            parse_args_and_env(&["--flush-ceiling".into(), "abc".into()], &base_env).is_err()
        );
    }

    #[test]
    fn cli_flags_fallbacks_duplicate_rejection_and_legacy_model_isolation() {
        // Legacy MIND_PERSONA_MODEL is ignored; RUNTIME_DIRECTORY unset falls back to STATE_DIRECTORY.
        let legacy_env = |key: &str| match key {
            "MIND_PERSONA_MODEL" => Some("legacy-4stage-model".into()),
            "RUNTIME_DIRECTORY" => None,
            "MIND_FACE_MAX_FLUSH_FAILURES" => Some("5".into()),
            "HUGINN_SESSION" => Some("custom-session".into()),
            "MIND_FACE_HUGINN_BIN" => Some("/custom/huginn".into()),
            "MIND_FACE_BWRAP_BIN" => Some("/custom/bwrap".into()),
            "MIND_FACE_AGY_BIN" => Some("custom-agy".into()),
            "PATH" => Some("/usr/bin".into()),
            other => base_env(other),
        };
        let parsed = parse_args_and_env(&[], &legacy_env).unwrap();
        assert_eq!(parsed.driver.model, DEFAULT_MODEL);
        assert_eq!(parsed.driver.forge_token_file, None);
        assert_eq!(parsed.driver.forge_user, None);
        assert_eq!(
            parsed.driver.socket_path,
            PathBuf::from("/var/lib/mind-persona-nibu/mind-chat/gate.sock")
        );
        assert_eq!(parsed.driver.max_flush_failures, 5);
        assert_eq!(parsed.driver.huginn_session.as_deref(), Some("custom-session"));
        assert_eq!(parsed.huginn_bin, PathBuf::from("/custom/huginn"));
        assert_eq!(parsed.bwrap_bin, PathBuf::from("/custom/bwrap"));
        assert_eq!(parsed.driver.agy_program, "custom-agy");
        assert!(parsed.driver.path_env.ends_with(":/usr/bin"));

        // Every CLI flag overrides env and trims CSV entries.
        let cli_args: Vec<String> = [
            "--instance", "eureka",
            "--endpoint", "rudp://127.0.0.1:19001",
            "--state-dir", "/tmp/st",
            "--socket", "/tmp/sock/g.sock",
            "--minds", " @a:gamecult.org , , @b:gamecult.org ",
            "--operator", " @op:gamecult.org ",
            "--self-sender", "@eureka:gamecult.org",
            "--oauth-file", "/tmp/oauth",
            "--flush-ceiling", "90000",
            "--idle-flush-s", "1200",
            "--daily-cap", "30",
            "--continuous",
            "--continuous-cooldown-s", "45",
            "--poll-s", "3",
            "--turn-idle-timeout-s", "90",
            "--turn-max-timeout-s", "400",
            "--huginn-bin", "/bin/hug",
            "--bwrap-bin", "/bin/bw",
            "--agy-bin", "my-agy",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let over = parse_args_and_env(&cli_args, &base_env).unwrap();
        assert_eq!(over.driver.instance.0, "eureka");
        assert_eq!(over.huginn_addr.unwrap().port(), 19001);
        assert_eq!(over.driver.state_dir, PathBuf::from("/tmp/st"));
        assert_eq!(over.driver.socket_path, PathBuf::from("/tmp/sock/g.sock"));
        assert_eq!(over.gate.minds, vec!["@a:gamecult.org", "@b:gamecult.org"]);
        assert_eq!(over.gate.operators, vec!["@op:gamecult.org"]);
        assert_eq!(over.gate.own_sender, "@eureka:gamecult.org");
        assert_eq!(over.driver.oauth_file, Some(PathBuf::from("/tmp/oauth")));
        assert_eq!(over.driver.flush_ceiling, 90_000);
        assert_eq!(over.driver.idle_flush_s, 1_200);
        assert_eq!(over.gate.daily_cap, Some(30));
        assert!(over.driver.continuous);
        assert_eq!(over.driver.continuous_cooldown_s, 45);
        assert_eq!(over.driver.poll_s, 3);
        assert_eq!(over.driver.turn_idle_timeout_s, 90);
        assert_eq!(over.driver.turn_max_timeout_s, 400);
        assert_eq!(over.huginn_bin, PathBuf::from("/bin/hug"));
        assert_eq!(over.bwrap_bin, PathBuf::from("/bin/bw"));
        assert_eq!(over.driver.agy_program, "my-agy");

        // Duplicate flags, missing required env, invalid slugs/RUDP/socket parent fail loudly.
        for dup in [
            ["--instance", "a", "--instance", "b"],
            ["--endpoint", "rudp://127.0.0.1:1", "--endpoint", "rudp://127.0.0.1:2"],
            ["--state-dir", "/a", "--state-dir", "/b"],
            ["--socket", "/a/s", "--socket", "/b/s"],
            ["--minds", "a", "--minds", "b"],
            ["--operators", "a", "--operator", "b"],
            ["--self-sender", "a", "--self-sender", "b"],
            ["--model", "a", "--model", "b"],
            ["--oauth-file", "/a", "--oauth-file", "/b"],
            ["--flush-ceiling", "1", "--flush-ceiling", "2"],
            ["--idle-flush-s", "1", "--idle-flush-s", "2"],
            ["--daily-turns", "1", "--daily-turns", "2"],
            ["--daily-cap", "1", "--daily-cap", "2"],
            ["--continuous-cooldown-s", "1", "--continuous-cooldown-s", "2"],
            ["--poll-s", "1", "--poll-s", "2"],
            ["--turn-idle-timeout-s", "1", "--turn-idle-timeout-s", "2"],
            ["--turn-max-timeout-s", "1", "--turn-max-timeout-s", "2"],
            ["--huginn-bin", "/a", "--huginn-bin", "/b"],
            ["--bwrap-bin", "/a", "--bwrap-bin", "/b"],
            ["--agy-bin", "a", "--agy-bin", "b"],
        ] {
            let v: Vec<String> = dup.into_iter().map(String::from).collect();
            assert!(parse_args_and_env(&v, &base_env).is_err(), "expected dup failure: {dup:?}");
        }
        assert!(parse_args_and_env(&["--continuous".into(), "--continuous".into()], &base_env).is_err());
        assert!(parse_args_and_env(&["--instance".into()], &base_env).is_err());
        assert!(parse_args_and_env(&["--instance".into(), "Bad_Slug!".into()], &base_env).is_err());
        assert!(parse_args_and_env(&["--endpoint".into(), "http://127.0.0.1:1".into()], &base_env).is_err());
        assert!(parse_args_and_env(&["--socket".into(), "bare.sock".into()], &base_env).is_err());
        assert!(parse_args_and_env(&["--daily-turns".into(), "nope".into()], &base_env).is_err());

        // Legacy codename env vars are ignored, and continuous/timeout bounds are enforced.
        let legacy_model_key = ["MIND_HYDRO", "GEN_MODEL"].concat();
        let legacy_cont_key = ["MIND_HYDRO", "GEN_CONTINUOUS"].concat();
        let legacy_turns_key = ["MIND_HYDRO", "GEN_DAILY_TURNS"].concat();
        let legacy_model_val = ["gemini-4-hydro", "gen-medium"].concat();
        let legacy_codename_env = |key: &str| {
            if key == legacy_model_key {
                Some(legacy_model_val.clone())
            } else if key == legacy_cont_key {
                Some("1".into())
            } else if key == legacy_turns_key {
                Some("12".into())
            } else {
                base_env(key)
            }
        };
        let ignored = parse_args_and_env(&[], &legacy_codename_env).unwrap();
        assert_eq!(ignored.driver.model, DEFAULT_MODEL);
        assert!(!ignored.driver.continuous);
        assert_eq!(ignored.driver.daily_turn_cap, DEFAULT_DAILY_TURN_CAP);

        let cont_default = parse_args_and_env(&["--continuous".into()], &base_env).unwrap();
        assert_eq!(cont_default.driver.daily_turn_cap, DEFAULT_CONTINUOUS_DAILY_TURN_CAP);
        assert_eq!(cont_default.driver.daily_turn_cap, 3_000);

        let bad_cont = |k: &str| if k == "MIND_FACE_CONTINUOUS" { Some("maybe".into()) } else { base_env(k) };
        assert!(parse_args_and_env(&[], &bad_cont).is_err());
        assert!(
            parse_args_and_env(&["--continuous".into(), "--continuous-cooldown-s".into(), "0".into()], &base_env).is_err()
        );
        assert!(
            parse_args_and_env(&["--turn-idle-timeout-s".into(), "300".into(), "--turn-max-timeout-s".into(), "200".into()], &base_env).is_err()
        );
        assert!(
            parse_args_and_env(&["--turn-idle-timeout-s".into(), "0".into()], &base_env).is_err()
        );
        assert!(parse_args_and_env(&["--poll-s".into(), "0".into()], &base_env).is_err());
        let zero_poll_env = |k: &str| if k == "MIND_FACE_POLL_S" { Some("0".into()) } else { base_env(k) };
        assert!(parse_args_and_env(&[], &zero_poll_env).is_err());

        let too_big = (MAX_DURATION_S + 1).to_string();
        for flag in [
            "--poll-s",
            "--continuous-cooldown-s",
            "--turn-idle-timeout-s",
            "--turn-max-timeout-s",
        ] {
            assert!(
                parse_args_and_env(&[flag.into(), too_big.clone()], &base_env).is_err(),
                "expected upper-bound failure for {flag}"
            );
        }
        let max_u64 = u64::MAX.to_string();
        for env_key in [
            "MIND_FACE_POLL_S",
            "MIND_FACE_CONTINUOUS_COOLDOWN_S",
            "MIND_FACE_TURN_IDLE_TIMEOUT_S",
            "MIND_FACE_TURN_MAX_TIMEOUT_S",
        ] {
            let big_env = |k: &str| if k == env_key { Some(max_u64.clone()) } else { base_env(k) };
            assert!(
                parse_args_and_env(&[], &big_env).is_err(),
                "expected upper-bound failure for {env_key}"
            );
        }

        for missing in [
            "EUREKA_INSTANCE",
            "HUGINN_ENDPOINT",
            "STATE_DIRECTORY",
            "BIFROST_CHAT_ENDPOINT",
        ] {
            let env_fn = |k: &str| if k == missing { None } else { base_env(k) };
            assert!(parse_args_and_env(&[], &env_fn).is_err(), "expected missing {missing} error");
        }
    }

    #[cfg(unix)]
    #[test]
    fn stop_signal_handler_sets_stop_flag() {
        STOP.store(false, Ordering::Release);
        handle_stop_signal(libc::SIGTERM);
        assert!(STOP.load(Ordering::Acquire));
        STOP.store(false, Ordering::Release);
    }

    #[test]
    fn mod_mode_parsing_defaults_overrides_and_fail_fast_checks() {
        let mod_env = |key: &str| match key {
            "EUREKA_INSTANCE" => Some("void".into()),
            "MIND_FACE_MODE" => Some("mod".into()),
            "MIND_MOD_ROOMS" => Some("#public:gamecult.org, #lounge:gamecult.org".into()),
            "MIND_MOD_AUDIT_ROOM" => Some(" #operator:gamecult.org ".into()),
            "MIND_MOD_PROTECTED_USERS" => Some("@trusted:gamecult.org".into()),
            "MIND_MOD_PROMPT_FILE" => Some("/etc/gamecult/void-mod.md".into()),
            "MIND_PERSONA_SELF_SENDER" => Some(" @void:gamecult.org ".into()),
            // Even if HUGINN_ENDPOINT / HUGINN_SESSION / host PATH are present in env, Mode::Mod must isolate them.
            "HUGINN_ENDPOINT" => Some("rudp://10.77.0.1:18878".into()),
            "HUGINN_SESSION" => Some("should-be-cleared".into()),
            "PATH" => Some("/opt/gamecult/huginn/current:/usr/bin".into()),
            "STATE_DIRECTORY" => Some("/var/lib/void-mod".into()),
            "BIFROST_CHAT_ENDPOINT" => Some("rudp://127.0.0.1:17884".into()),
            "BIFROST_CHAT_KEY_FILE" => Some("/run/credentials/chat-key".into()),
            _ => None,
        };
        let parsed = parse_args_and_env(&[], &mod_env).unwrap();
        assert_eq!(parsed.driver.mode, Mode::Mod);
        assert_eq!(parsed.driver.huginn_endpoint, None);
        assert_eq!(parsed.driver.huginn_session, None);
        assert_eq!(parsed.driver.forge_token_file, None);
        assert_eq!(parsed.driver.forge_user, None);
        assert_eq!(parsed.huginn_addr, None);
        assert_eq!(parsed.driver.mod_rooms, vec!["#public:gamecult.org", "#lounge:gamecult.org"]);
        assert_eq!(parsed.gate.mod_rooms, vec!["#public:gamecult.org", "#lounge:gamecult.org"]);
        assert_eq!(parsed.gate.mod_audit_room.as_deref(), Some("#operator:gamecult.org"));
        assert_eq!(parsed.gate.own_sender, "@void:gamecult.org");
        assert_eq!(parsed.gate.protected_users, vec!["@trusted:gamecult.org"]);
        assert_eq!(parsed.driver.mod_prompt_file, Some(PathBuf::from("/etc/gamecult/void-mod.md")));
        assert_eq!(parsed.driver.mod_batch_window_s, DEFAULT_MOD_BATCH_WINDOW_S);
        assert_eq!(parsed.driver.mod_batch_size, DEFAULT_MOD_BATCH_SIZE);
        assert_eq!(parsed.driver.daily_turn_cap, DEFAULT_MOD_DAILY_TURN_CAP);
        assert_eq!(parsed.driver.daily_turn_cap, 500);
        assert_eq!(parsed.gate.daily_cap, Some(DEFAULT_MOD_DAILY_CAP));
        assert_eq!(parsed.gate.daily_mod_cap, Some(DEFAULT_MOD_DAILY_CAP));
        assert_eq!(
            parsed.driver.mind_chat_bin,
            Some(PathBuf::from(DEFAULT_MIND_CHAT_BIN))
        );
        assert_eq!(parsed.driver.path_env, SANDBOX_MOD_PATH);

        // CLI overrides in mod mode.
        let cli_over = parse_args_and_env(
            &[
                "--mode", "mod",
                "--mod-batch-window-s", "45",
                "--mod-batch-size", "15",
                "--mod-daily-cap", "30",
                "--mind-chat-bin", "/tmp/bin/mind-chat",
            ]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>(),
            &mod_env,
        )
        .unwrap();
        assert_eq!(cli_over.driver.mod_batch_window_s, 45);
        assert_eq!(cli_over.driver.mod_batch_size, 15);
        assert_eq!(cli_over.gate.daily_mod_cap, Some(30));
        assert_eq!(cli_over.driver.mind_chat_bin, Some(PathBuf::from("/tmp/bin/mind-chat")));

        // Fail fast: empty mod_rooms, missing mod_prompt_file, mod_batch_window_s == 0,
        // mod_batch_size == 0, mod_audit_room overlapping mod_rooms, unknown mode.
        let no_rooms = |k: &str| if k == "MIND_MOD_ROOMS" { Some(" , ".into()) } else { mod_env(k) };
        assert!(parse_args_and_env(&[], &no_rooms).is_err());

        let no_prompt = |k: &str| if k == "MIND_MOD_PROMPT_FILE" { None } else { mod_env(k) };
        assert!(parse_args_and_env(&[], &no_prompt).is_err());

        assert!(
            parse_args_and_env(&["--mod-batch-window-s".into(), "0".into()], &mod_env).is_err()
        );
        assert!(
            parse_args_and_env(&["--mod-batch-size".into(), "0".into()], &mod_env).is_err()
        );
        let overlap = |k: &str| if k == "MIND_MOD_AUDIT_ROOM" { Some("#public:gamecult.org".into()) } else { mod_env(k) };
        assert!(parse_args_and_env(&[], &overlap).is_err());
        let overlap_case = |k: &str| if k == "MIND_MOD_AUDIT_ROOM" { Some("#PUBLIC:GAMECULT.ORG".into()) } else { mod_env(k) };
        assert!(parse_args_and_env(&[], &overlap_case).is_err());
        assert!(parse_args_and_env(&["--mode".into(), "bogus".into()], &mod_env).is_err());
        assert!(parse_args_and_env(&["--continuous".into()], &mod_env).is_err());
        let mod_cont_env = |k: &str| if k == "MIND_FACE_CONTINUOUS" { Some("1".into()) } else { mod_env(k) };
        assert!(parse_args_and_env(&[], &mod_cont_env).is_err());
        let mod_forge_tok_env = |k: &str| {
            if k == "MIND_FACE_FORGE_TOKEN_FILE" {
                Some("/run/cred/forge-token".into())
            } else {
                mod_env(k)
            }
        };
        assert!(parse_args_and_env(&[], &mod_forge_tok_env).is_err());
        let mod_forge_user_env = |k: &str| {
            if k == "MIND_FACE_FORGE_USER" {
                Some("void-face".into())
            } else {
                mod_env(k)
            }
        };
        assert!(parse_args_and_env(&[], &mod_forge_user_env).is_err());
    }

    #[test]
    fn rejects_socket_dir_equal_to_or_ancestor_of_state_dir() {
        for bad_sock in [
            "/var/lib/mind-persona-nibu/gate.sock",
            "/var/lib/gate.sock",
            "/gate.sock",
            "/var/lib/mind-persona-nibu/sub/../gate.sock",
        ] {
            let err = parse_args_and_env(
                &["--socket".into(), bad_sock.into()],
                &base_env,
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("must not equal or be an ancestor"),
                "socket={bad_sock}: {err}"
            );
        }

        // Subdirectory under state_dir (default fallback) and sibling directory remain valid.
        assert!(
            parse_args_and_env(
                &["--socket".into(), "/var/lib/mind-persona-nibu/mind-chat/gate.sock".into()],
                &base_env,
            )
            .is_ok()
        );
        assert!(
            parse_args_and_env(
                &["--socket".into(), "/run/mind-persona-nibu/mind-chat/gate.sock".into()],
                &base_env,
            )
            .is_ok()
        );
    }
}
