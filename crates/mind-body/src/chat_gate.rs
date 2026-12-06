//! Host Matrix mouth gate and shared dual-mode `Engine` for `mind-chat`.
//!
//! Keeps `BIFROST_CHAT_KEY_FILE` outside `bwrap` and pins `persona = instance`
//! on every mouth request so sandboxed tools cannot impersonate peers. Persists
//! per-room `seen_event_id` (updated only when `pending` or `tail` displays
//! room events, never bumped blindly on `RoomMoved`), unsettled 1800s
//! `pending_send`, `MIND_RUN_BACKSTOP` (via `heartbeat::line_facts`), and the
//! UTC daily outbound send cap atomically in `<state-dir>/chat-gate.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use chrono::DateTime;
use eureka_pipeline::Slug;
use serde::{Deserialize, Serialize};

use crate::chat_client::{
    Chat, ChatDelivery, ChatOpenDirectRequest, ChatRead, ChatSendRequest, DirectOutcome, MouthRefused, Reading,
    Refusal, SendBasis, TailLine, reply_warnings,
};
use crate::heartbeat::{EXCHANGE_MINUTES, FactLine, MIND_RUN_BACKSTOP, line_facts};

/// Canonical state file inside `state_dir`.
pub const STATE_FILE: &str = "chat-gate.json";
/// How long an unsettled send stays open for `--resend` (seconds).
pub const UNSETTLED_WINDOW_S: i64 = 1800;

const UNSETTLED_WINDOW_MS: u64 = (UNSETTLED_WINDOW_S as u64) * 1000;
const ROOM_LINES_CAP: usize = 32;

/// Host gate / engine configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub instance: Slug,
    pub state_dir: PathBuf,
    pub minds: Vec<String>,
    pub operators: Vec<String>,
    pub own_sender: String,
    pub daily_cap: Option<u32>,
}

/// One client operation sent to `Engine` (either directly or over the Unix gate socket).
/// Intentionally carries no `persona` field: the host engine owns `config.instance`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Pending { ack: bool },
    Tail { room: Option<String> },
    Say { room: String, text: Option<String>, resend: Option<String> },
    Ack { through: u64 },
    MarkRead { room: String, event: String, at_unix_ms: u64 },
    OpenDirect { user: String, text: String },
    Status,
}

/// Plain-text response and process exit code (`0` ok, `1` refused, `2` invalid input, `3` unavailable).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub exit: u8,
    pub stdout: String,
    pub stderr: String,
}

impl Answer {
    fn ok(stdout: impl Into<String>) -> Self {
        Self { exit: 0, stdout: stdout.into(), stderr: String::new() }
    }

    fn refused(stdout: impl Into<String>) -> Self {
        Self { exit: 1, stdout: stdout.into(), stderr: String::new() }
    }

    fn invalid(stderr: impl Into<String>) -> Self {
        Self { exit: 2, stdout: String::new(), stderr: stderr.into() }
    }

    fn unavailable(stderr: impl Into<String>) -> Self {
        Self { exit: 3, stdout: String::new(), stderr: stderr.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct GateState {
    instance: String,
    after_seq: u64,
    since_unix_ms: u64,
    next_send_seq: u64,
    daily_says: DailySays,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
    #[serde(default)]
    rooms: BTreeMap<String, RoomState>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct DailySays {
    utc_day: String,
    count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct RoomState {
    seen_event_id: Option<String>,
    seen_at_unix_ms: u64,
    pending_send: Option<PendingSend>,
    #[serde(default)]
    lines: Vec<RecordedLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingSend {
    request_id: String,
    text: String,
    basis: Option<SendBasis>,
    started_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RecordedLine {
    event_id: String,
    sender: String,
    at_unix_ms: u64,
}

/// Stateful host gate engine driving a `Chat` mouth.
pub struct Engine<C: Chat> {
    config: Config,
    chat: C,
    state_path: PathBuf,
    state: GateState,
    warned_replies: BTreeSet<String>,
}

impl<C: Chat> Engine<C> {
    /// Opens (or initializes) `<state_dir>/chat-gate.json` for `config.instance`.
    pub fn open(config: Config, chat: C, now_ms: u64) -> Result<Self> {
        config.instance.validate_slug().map_err(|refusal| anyhow!("invalid instance slug: {refusal:?}"))?;
        ensure!(!config.own_sender.trim().is_empty(), "own-sender must not be empty");
        fs::create_dir_all(&config.state_dir)
            .with_context(|| format!("failed to create state dir {}", config.state_dir.display()))?;
        let state_path = config.state_dir.join(STATE_FILE);
        let state = if state_path.exists() {
            let text = fs::read_to_string(&state_path)
                .with_context(|| format!("failed to read {}", state_path.display()))?;
            let loaded: GateState = serde_json::from_str(&text)
                .with_context(|| format!("failed to parse {}", state_path.display()))?;
            ensure!(
                loaded.instance == config.instance.0,
                "chat-gate state belongs to instance {}, not {}",
                loaded.instance,
                config.instance.0
            );
            loaded
        } else {
            let fresh = GateState {
                instance: config.instance.0.clone(),
                after_seq: 0,
                since_unix_ms: now_ms,
                next_send_seq: 1,
                daily_says: DailySays { utc_day: utc_day(now_ms), count: 0 },
                aliases: BTreeMap::new(),
                rooms: BTreeMap::new(),
            };
            write_state_atomic(&state_path, &fresh)?;
            fresh
        };
        Ok(Self { config, chat, state_path, state, warned_replies: BTreeSet::new() })
    }

    /// Executes one gate request against the mouth and updates state atomically.
    pub fn handle(&mut self, request: Request, now_ms: u64) -> Result<Answer> {
        match request {
            Request::Pending { ack } => self.pending(ack),
            Request::Tail { room } => self.tail(room),
            Request::Say { room, text, resend } => self.say(room, text, resend, now_ms),
            Request::Ack { through } => self.ack(through),
            Request::MarkRead { room, event, at_unix_ms } => self.mark_read(room, event, at_unix_ms),
            Request::OpenDirect { user, text } => self.open_direct(user, text, now_ms),
            Request::Status => Ok(Answer::ok(self.render_status(now_ms))),
        }
    }

    fn all_minds(&self) -> Vec<String> {
        let mut minds = self.config.minds.clone();
        if !minds.iter().any(|mind| mind == &self.config.own_sender) {
            minds.push(self.config.own_sender.clone());
        }
        minds
    }

    fn canonical_room(&self, room: &str) -> String {
        self.state.aliases.get(room).cloned().unwrap_or_else(|| room.to_string())
    }

    fn pending(&mut self, ack: bool) -> Result<Answer> {
        let pending = match self.chat.pending(self.state.after_seq) {
            Ok(pending) => pending,
            Err(err) => return Ok(mouth_error_answer(&err)),
        };
        if pending.persona != self.config.instance.0 {
            return Ok(Answer::refused(format!(
                "Refused PersonaMismatch: mouth answered for {}, expected {}",
                pending.persona, self.config.instance.0
            )));
        }

        let mut lines = Vec::new();
        for warning in reply_warnings(&pending, &mut self.warned_replies) {
            lines.push(format!("warning {warning}"));
        }

        let minds = self.all_minds();
        let window_ms = u64::try_from(EXCHANGE_MINUTES * 60_000).unwrap_or(0);
        let fact_lines = collect_delivery_fact_lines(&pending.deliveries);
        let facts = line_facts(
            &fact_lines.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
            &self.config.own_sender,
            &minds,
            &[],
            window_ms,
        );
        let batch_hit_backstop = facts.iter().any(|fact| fact.mind_run >= MIND_RUN_BACKSTOP);

        let mut max_seq = self.state.after_seq;
        let mut touched_rooms = BTreeSet::new();
        for delivery in &pending.deliveries {
            max_seq = max_seq.max(delivery.seq);
            if delivery.room_id != delivery.room_alias {
                self.state.aliases.insert(delivery.room_id.clone(), delivery.room_alias.clone());
            }
            let room_key = delivery.room_alias.clone();
            touched_rooms.insert(room_key.clone());
            let room = self.state.rooms.entry(room_key).or_default();
            for ctx in &delivery.context {
                record_line(
                    room,
                    RecordedLine {
                        event_id: format!("ctx:{}:{}", ctx.at_unix_ms, ctx.sender),
                        sender: ctx.sender.clone(),
                        at_unix_ms: ctx.at_unix_ms,
                    },
                    true,
                );
            }
            record_line(
                room,
                RecordedLine {
                    event_id: delivery.event_id.clone(),
                    sender: delivery.sender.clone(),
                    at_unix_ms: delivery.at_unix_ms,
                },
                false,
            );
            advance_seen(room, &delivery.event_id, delivery.at_unix_ms);
            lines.push(format_delivery(delivery));
        }

        if pending.deliveries.is_empty() {
            lines.push("none".to_string());
        }
        for gap in &pending.tail_gaps {
            lines.push(format!("tail_gap {gap}"));
        }
        let trailing_hit_backstop = touched_rooms.iter().any(|room_key| {
            let Some(room) = self.state.rooms.get(room_key) else { return false };
            let last_at = room.lines.last().map(|line| line.at_unix_ms).unwrap_or(0);
            trailing_mind_run(room, room_key, &self.config.own_sender, &minds, last_at) >= MIND_RUN_BACKSTOP
        });
        if batch_hit_backstop || trailing_hit_backstop {
            lines.push(format!("backstop: MIND_RUN_BACKSTOP ({MIND_RUN_BACKSTOP}) reached"));
        }

        if ack && max_seq > self.state.after_seq {
            if let Err(err) = self.chat.ack(max_seq) {
                write_state_atomic(&self.state_path, &self.state)?;
                return Ok(mouth_error_answer(&err));
            }
            self.state.after_seq = max_seq;
            lines.push(format!("acked {max_seq}"));
        }
        write_state_atomic(&self.state_path, &self.state)?;
        Ok(Answer::ok(lines.join("\n")))
    }

    fn tail(&mut self, room_filter: Option<String>) -> Result<Answer> {
        if let Some(ref room) = room_filter
            && room.trim().is_empty()
        {
            return Ok(Answer::invalid("InvalidInput: --room must not be blank"));
        }
        let pending = match self.chat.pending(self.state.after_seq) {
            Ok(pending) => pending,
            Err(err) => return Ok(mouth_error_answer(&err)),
        };
        if pending.persona != self.config.instance.0 {
            return Ok(Answer::refused(format!(
                "Refused PersonaMismatch: mouth answered for {}, expected {}",
                pending.persona, self.config.instance.0
            )));
        }

        let canonical_filter = room_filter.as_deref().map(|r| self.canonical_room(r));
        let mut lines = Vec::new();
        let tail_entries = pending.tail.unwrap_or_default();
        for entry in &tail_entries {
            if let Some(ref filter) = canonical_filter
                && &entry.room != filter
                && room_filter.as_deref() != Some(entry.room.as_str())
            {
                continue;
            }
            let room = self.state.rooms.entry(entry.room.clone()).or_default();
            record_line(
                room,
                RecordedLine {
                    event_id: entry.event_id.clone(),
                    sender: entry.sender.clone(),
                    at_unix_ms: entry.at_unix_ms,
                },
                false,
            );
            advance_seen(room, &entry.event_id, entry.at_unix_ms);
            lines.push(format_tail_line(entry));
        }

        if lines.is_empty() {
            lines.push("none".to_string());
        }
        for gap in &pending.tail_gaps {
            if let Some(ref filter) = canonical_filter
                && gap != filter
                && room_filter.as_deref() != Some(gap.as_str())
            {
                continue;
            }
            lines.push(format!("tail_gap {gap}"));
        }

        write_state_atomic(&self.state_path, &self.state)?;
        Ok(Answer::ok(lines.join("\n")))
    }

    fn say(&mut self, room_arg: String, text: Option<String>, resend: Option<String>, now_ms: u64) -> Result<Answer> {
        let room_arg = room_arg.trim().to_string();
        if room_arg.is_empty() {
            return Ok(Answer::invalid("InvalidInput: --room must not be blank"));
        }
        if text.is_some() == resend.is_some() {
            return Ok(Answer::invalid("InvalidInput: pass exactly one of --text or --resend"));
        }

        let room_key = self.canonical_room(&room_arg);
        let is_resend = resend.is_some();
        let send_request = if let Some(resend_id) = resend {
            let pending = match self.state.rooms.get(&room_key).and_then(|r| r.pending_send.clone()) {
                Some(pending) => pending,
                None => {
                    return Ok(Answer::refused(format!(
                        "Refused ResendUnknown: no unsettled pending send for {room_arg}"
                    )));
                }
            };
            if pending.request_id != resend_id {
                return Ok(Answer::refused(format!(
                    "Refused ResendUnknown: unsettled pending send is {} not {resend_id}",
                    pending.request_id
                )));
            }
            if now_ms.saturating_sub(pending.started_unix_ms) >= UNSETTLED_WINDOW_MS {
                if let Some(room) = self.state.rooms.get_mut(&room_key) {
                    room.pending_send = None;
                }
                write_state_atomic(&self.state_path, &self.state)?;
                return Ok(Answer::refused(format!(
                    "Refused ResendUnknown: pending send {resend_id} exceeded {UNSETTLED_WINDOW_S}s window"
                )));
            }
            ChatSendRequest {
                request_id: pending.request_id,
                persona: self.config.instance.0.clone(),
                room_alias: room_arg.clone(),
                text: pending.text,
                basis: pending.basis,
                resend: true,
            }
        } else {
            let text = text.unwrap_or_default();
            if text.trim().is_empty() {
                return Ok(Answer::invalid("InvalidInput: --text must not be blank"));
            }
            if let Some(existing) = self.state.rooms.get(&room_key).and_then(|r| r.pending_send.clone()) {
                if now_ms.saturating_sub(existing.started_unix_ms) < UNSETTLED_WINDOW_MS {
                    return Ok(Answer::refused(format!(
                        "Refused room_unsettled: pending send {} is unsettled for {room_arg}; retry with --resend {}",
                        existing.request_id, existing.request_id
                    )));
                }
                if let Some(room) = self.state.rooms.get_mut(&room_key) {
                    room.pending_send = None;
                }
                write_state_atomic(&self.state_path, &self.state)?;
            }

            if let Some(refused) = self.check_daily_cap(now_ms) {
                return Ok(refused);
            }

            let minds = self.all_minds();
            if let Some(room) = self.state.rooms.get(&room_key) {
                let run = trailing_mind_run(room, &room_key, &self.config.own_sender, &minds, now_ms);
                if run >= MIND_RUN_BACKSTOP {
                    return Ok(Answer::refused(format!(
                        "Refused mind_run_backstop: {run} consecutive Mind lines in {room_arg} within {EXCHANGE_MINUTES}m"
                    )));
                }
            }

            let request_id = format!("mc-{now_ms}-{}", self.state.next_send_seq);
            self.state.next_send_seq += 1;
            let seen_event_id = self.state.rooms.get(&room_key).and_then(|r| r.seen_event_id.clone());
            let basis = SendBasis { seen_event_id, since_unix_ms: self.state.since_unix_ms };
            let pending = PendingSend {
                request_id: request_id.clone(),
                text: text.clone(),
                basis: Some(basis.clone()),
                started_unix_ms: now_ms,
            };
            self.state.rooms.entry(room_key.clone()).or_default().pending_send = Some(pending);
            write_state_atomic(&self.state_path, &self.state)?;

            ChatSendRequest {
                request_id,
                persona: self.config.instance.0.clone(),
                room_alias: room_arg.clone(),
                text,
                basis: Some(basis),
                resend: false,
            }
        };

        let req_id = send_request.request_id.clone();
        match self.chat.send(&send_request) {
            Ok(receipt) => match (receipt.event_id, receipt.refusal) {
                (_, Some(refusal)) => match refusal.reading(is_resend) {
                    Reading::NoAnswer => Ok(Answer::unavailable(format!(
                        "Unavailable: {} on {req_id}; retry with --resend {req_id}",
                        refusal.name()
                    ))),
                    Reading::NotSent | Reading::Unknown | Reading::Declined => {
                        if let Some(room) = self.state.rooms.get_mut(&room_key) {
                            room.pending_send = None;
                        }
                        write_state_atomic(&self.state_path, &self.state)?;
                        if refusal == Refusal::RoomMoved {
                            let newer = if receipt.newer.is_empty() {
                                "-".to_string()
                            } else {
                                receipt.newer.join(",")
                            };
                            Ok(Answer::refused(format!("Refused RoomMoved newer={newer}")))
                        } else {
                            Ok(Answer::refused(format!("Refused {}", refusal.name())))
                        }
                    }
                },
                (Some(event_id), None) => {
                    let room = self.state.rooms.entry(room_key).or_default();
                    room.pending_send = None;
                    record_line(
                        room,
                        RecordedLine {
                            event_id: event_id.clone(),
                            sender: self.config.own_sender.clone(),
                            at_unix_ms: now_ms,
                        },
                        false,
                    );
                    self.increment_daily_says(now_ms);
                    write_state_atomic(&self.state_path, &self.state)?;
                    Ok(Answer::ok(format!("Posted {event_id} request_id={req_id}")))
                }
                (None, None) => {
                    if let Some(room) = self.state.rooms.get_mut(&room_key) {
                        room.pending_send = None;
                    }
                    write_state_atomic(&self.state_path, &self.state)?;
                    let reason = if is_resend { "ResendUnknown" } else { "NotSent" };
                    Ok(Answer::refused(format!("Refused {reason}")))
                }
            },
            Err(err) => {
                if let Some(MouthRefused(refusal)) = err.downcast_ref::<MouthRefused>() {
                    match refusal.reading(is_resend) {
                        Reading::NoAnswer => Ok(Answer::unavailable(format!(
                            "Unavailable: {} on {req_id}; retry with --resend {req_id}",
                            refusal.name()
                        ))),
                        Reading::NotSent | Reading::Unknown | Reading::Declined => {
                            if let Some(room) = self.state.rooms.get_mut(&room_key) {
                                room.pending_send = None;
                            }
                            write_state_atomic(&self.state_path, &self.state)?;
                            Ok(Answer::refused(format!("Refused {}", refusal.name())))
                        }
                    }
                } else {
                    Ok(Answer::unavailable(format!(
                        "Unavailable: {err:#}; retry with --resend {req_id}"
                    )))
                }
            }
        }
    }

    fn ack(&mut self, through: u64) -> Result<Answer> {
        if let Err(err) = self.chat.ack(through) {
            return Ok(mouth_error_answer(&err));
        }
        self.state.after_seq = self.state.after_seq.max(through);
        write_state_atomic(&self.state_path, &self.state)?;
        Ok(Answer::ok(format!("Acked {through}")))
    }

    fn mark_read(&mut self, room: String, event: String, at_unix_ms: u64) -> Result<Answer> {
        let room = room.trim().to_string();
        let event = event.trim().to_string();
        if room.is_empty() || event.is_empty() {
            return Ok(Answer::invalid("InvalidInput: --room and --event must not be blank"));
        }
        let read = ChatRead {
            persona: self.config.instance.0.clone(),
            room: room.clone(),
            event_id: event.clone(),
            at_unix_ms,
        };
        if let Err(err) = self.chat.read(&read) {
            return Ok(mouth_error_answer(&err));
        }
        Ok(Answer::ok(format!("Read {room} {event}")))
    }

    fn open_direct(&mut self, user: String, text: String, now_ms: u64) -> Result<Answer> {
        let user = user.trim().to_string();
        if user.is_empty() || text.trim().is_empty() {
            return Ok(Answer::invalid("InvalidInput: --user and --text must not be blank"));
        }
        if let Some(refused) = self.check_daily_cap(now_ms) {
            return Ok(refused);
        }
        let request_id = format!("od-{now_ms}-{}", self.state.next_send_seq);
        self.state.next_send_seq += 1;
        write_state_atomic(&self.state_path, &self.state)?;

        let request = ChatOpenDirectRequest {
            request_id,
            persona: self.config.instance.0.clone(),
            user_id: user,
            text,
        };
        let receipt = match self.chat.open_direct(&request) {
            Ok(receipt) => receipt,
            Err(err) => return Ok(mouth_error_answer(&err)),
        };
        match receipt.outcome {
            DirectOutcome::Opened => {
                self.increment_daily_says(now_ms);
                write_state_atomic(&self.state_path, &self.state)?;
                Ok(Answer::ok(format!(
                    "Opened room={} event={}",
                    receipt.room_id.as_deref().unwrap_or("-"),
                    receipt.event_id.as_deref().unwrap_or("-")
                )))
            }
            DirectOutcome::Existing => Ok(Answer::ok(format!(
                "Existing room={} event={}",
                receipt.room_id.as_deref().unwrap_or("-"),
                receipt.event_id.as_deref().unwrap_or("-")
            ))),
            DirectOutcome::SendFailed => Ok(Answer::unavailable("Unavailable: SendFailed")),
            other => Ok(Answer::refused(format!("Refused {}", other.name()))),
        }
    }

    fn check_daily_cap(&self, now_ms: u64) -> Option<Answer> {
        let cap = self.config.daily_cap?;
        let today = utc_day(now_ms);
        let used = if self.state.daily_says.utc_day == today { self.state.daily_says.count } else { 0 };
        (used >= cap).then(|| Answer::refused(format!("Refused daily_cap: {used}/{cap} outbound sends on {today}")))
    }

    fn increment_daily_says(&mut self, now_ms: u64) {
        let today = utc_day(now_ms);
        if self.state.daily_says.utc_day == today {
            self.state.daily_says.count += 1;
        } else {
            self.state.daily_says = DailySays { utc_day: today, count: 1 };
        }
    }

    fn render_status(&self, now_ms: u64) -> String {
        let today = utc_day(now_ms);
        let used = if self.state.daily_says.utc_day == today { self.state.daily_says.count } else { 0 };
        let cap = self.config.daily_cap.map_or_else(|| "none".to_string(), |c| c.to_string());
        let mut out = format!(
            "instance {}\nafter_seq {}\nsince_unix_ms {}\ndaily_says {}/{}\n",
            self.state.instance, self.state.after_seq, self.state.since_unix_ms, used, cap
        );
        let minds = self.all_minds();
        for (room_key, room) in &self.state.rooms {
            let seen = room.seen_event_id.as_deref().unwrap_or("-");
            let pending = room.pending_send.as_ref().map_or("-", |p| p.request_id.as_str());
            let run = trailing_mind_run(room, room_key, &self.config.own_sender, &minds, now_ms);
            out.push_str(&format!("room {room_key} seen={seen} pending={pending} mind_run={run}\n"));
        }
        out.pop();
        out
    }
}

/// Runs the host gate on a `0600` Unix socket until stopped or an I/O error occurs.
pub fn serve_gate(config: Config, chat: impl Chat, socket: &Path, now_ms: impl Fn() -> u64) -> Result<()> {
    socket::serve(config, chat, socket, now_ms, None)
}

/// Sends one `Request` to a running `mind-chat gate` Unix socket.
pub fn call_socket(socket: &Path, request: &Request) -> Result<Answer> {
    socket::call(socket, request)
}

#[cfg(unix)]
mod socket {
    use std::fs::{self, Permissions};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::time::Duration;

    use anyhow::{Context, Result};

    use super::{Answer, Config, Engine, Request};
    use crate::chat_client::Chat;

    const MAX_LINE_BYTES: u64 = 1024 * 1024;
    const IO_TIMEOUT: Duration = Duration::from_secs(30);

    pub(super) fn serve(
        config: Config,
        chat: impl Chat,
        socket: &Path,
        now_ms: impl Fn() -> u64,
        max_requests: Option<usize>,
    ) -> Result<()> {
        let mut engine = Engine::open(config, chat, now_ms())?;
        if let Some(parent) = socket.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
        }
        if socket.exists() {
            fs::remove_file(socket).with_context(|| format!("failed to remove stale socket {}", socket.display()))?;
        }
        let listener = UnixListener::bind(socket)
            .with_context(|| format!("failed to bind chat gate socket {}", socket.display()))?;
        fs::set_permissions(socket, Permissions::from_mode(0o600))
            .with_context(|| format!("failed to chmod 0600 {}", socket.display()))?;

        let mut served = 0usize;
        for stream in listener.incoming() {
            let mut stream = stream.context("accept failed on chat gate socket")?;
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            let answer = handle_stream(&mut engine, &stream, &now_ms);
            let encoded = serde_json::to_string(&answer)?;
            let _ = writeln!(stream, "{encoded}").and_then(|()| stream.flush());
            served += 1;
            if max_requests.is_some_and(|max| served >= max) {
                break;
            }
        }
        Ok(())
    }

    fn handle_stream<C: Chat>(engine: &mut Engine<C>, stream: &UnixStream, now_ms: &dyn Fn() -> u64) -> Answer {
        let mut reader = BufReader::new(stream.take(MAX_LINE_BYTES));
        let mut line = String::new();
        if let Err(err) = reader.read_line(&mut line) {
            return Answer::unavailable(format!("Unavailable: socket read failed: {err}"));
        }
        let request: Request = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(err) => return Answer::invalid(format!("InvalidInput: malformed gate request: {err}")),
        };
        match engine.handle(request, now_ms()) {
            Ok(answer) => answer,
            Err(err) => Answer::unavailable(format!("Unavailable: {err:#}")),
        }
    }

    pub(super) fn call(socket: &Path, request: &Request) -> Result<Answer> {
        let mut stream = UnixStream::connect(socket)
            .with_context(|| format!("could not connect to chat gate socket {}", socket.display()))?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let encoded = serde_json::to_string(request)?;
        writeln!(stream, "{encoded}")?;
        stream.flush()?;
        let mut reader = BufReader::new(stream.take(MAX_LINE_BYTES));
        let mut line = String::new();
        reader.read_line(&mut line)?;
        serde_json::from_str(&line).context("chat gate returned invalid JSON answer")
    }
}

#[cfg(not(unix))]
mod socket {
    use std::path::Path;

    use anyhow::{Result, bail};

    use super::{Answer, Config, Request};
    use crate::chat_client::Chat;

    pub(super) fn serve(
        _config: Config,
        _chat: impl Chat,
        _socket: &Path,
        _now_ms: impl Fn() -> u64,
        _max_requests: Option<usize>,
    ) -> Result<()> {
        bail!("mind-chat Unix socket gate is only supported on Unix")
    }

    pub(super) fn call(_socket: &Path, _request: &Request) -> Result<Answer> {
        bail!("mind-chat Unix socket gate is only supported on Unix")
    }
}

fn mouth_error_answer(err: &anyhow::Error) -> Answer {
    if let Some(MouthRefused(refusal)) = err.downcast_ref::<MouthRefused>() {
        Answer::refused(format!("Refused {}", refusal.name()))
    } else {
        Answer::unavailable(format!("Unavailable: {err:#}"))
    }
}

fn advance_seen(room: &mut RoomState, event_id: &str, at_unix_ms: u64) {
    if room.seen_event_id.is_none() || at_unix_ms >= room.seen_at_unix_ms {
        room.seen_event_id = Some(event_id.to_string());
        room.seen_at_unix_ms = at_unix_ms;
    }
}

fn record_line(room: &mut RoomState, line: RecordedLine, is_context: bool) {
    if is_context {
        if room.lines.iter().any(|held| held.at_unix_ms == line.at_unix_ms && held.sender == line.sender) {
            return;
        }
    } else {
        room.lines.retain(|held| {
            held.event_id != line.event_id
                && !(held.event_id.starts_with("ctx:")
                    && held.at_unix_ms == line.at_unix_ms
                    && held.sender == line.sender)
        });
    }
    if !room.lines.iter().any(|held| held.event_id == line.event_id) {
        room.lines.push(line);
        room.lines.sort_by_key(|held| held.at_unix_ms);
        if room.lines.len() > ROOM_LINES_CAP {
            let drop_count = room.lines.len() - ROOM_LINES_CAP;
            room.lines.drain(..drop_count);
        }
    }
}

fn trailing_mind_run(room: &RoomState, room_key: &str, own_sender: &str, minds: &[String], now_ms: u64) -> usize {
    let window_ms = u64::try_from(EXCHANGE_MINUTES * 60_000).unwrap_or(0);
    let mut fact_lines: Vec<FactLine<'_>> = room
        .lines
        .iter()
        .map(|line| FactLine { sender: &line.sender, room: room_key, at_ms: line.at_unix_ms })
        .collect();
    fact_lines.push(FactLine { sender: own_sender, room: room_key, at_ms: now_ms });
    line_facts(&fact_lines, own_sender, minds, &[], window_ms)
        .last()
        .map_or(0, |facts| facts.mind_run)
}

fn collect_delivery_fact_lines<'a>(deliveries: &'a [ChatDelivery]) -> Vec<(FactLine<'a>, Option<usize>)> {
    let mut lines: Vec<(FactLine<'a>, Option<usize>)> = Vec::new();
    for (index, delivery) in deliveries.iter().enumerate() {
        let room = delivery.room_alias.as_str();
        for ctx in &delivery.context {
            if !lines
                .iter()
                .any(|(held, _)| held.room == room && held.sender == ctx.sender && held.at_ms == ctx.at_unix_ms)
            {
                lines.push((FactLine { sender: &ctx.sender, room, at_ms: ctx.at_unix_ms }, None));
            }
        }
        match lines
            .iter_mut()
            .find(|(held, _)| held.room == room && held.sender == delivery.sender && held.at_ms == delivery.at_unix_ms)
        {
            Some((_, slot)) => *slot = Some(index),
            None => lines.push((
                FactLine { sender: &delivery.sender, room, at_ms: delivery.at_unix_ms },
                Some(index),
            )),
        }
    }
    lines.sort_by_key(|(line, _)| line.at_ms);
    lines
}

fn format_delivery(delivery: &ChatDelivery) -> String {
    let basis = delivery.basis.map_or("none", |b| b.name());
    let mut extra = String::new();
    if delivery.is_direct {
        extra.push_str(" direct=true");
    }
    if let Some(reply) = delivery.reply_to.quote() {
        extra.push_str(&format!(" reply_to={}({})", reply.event_id, reply.sender));
    }
    if let Some(image) = &delivery.image {
        extra.push_str(&format!(" image={}", image.path));
    }
    format!(
        "delivery seq={} room={} room_id={} event={} at={} sender={} form={} basis={}{} body={}",
        delivery.seq,
        delivery.room_alias,
        delivery.room_id,
        delivery.event_id,
        shown_ms(delivery.at_unix_ms),
        delivery.sender,
        delivery.form.name(),
        basis,
        extra,
        one_line(&delivery.text),
    )
}

fn format_tail_line(line: &TailLine) -> String {
    let basis = line.basis.map_or("none", |b| b.name());
    let mut extra = String::new();
    if let Some(reply) = line.reply_to.quote() {
        extra.push_str(&format!(" reply_to={}({})", reply.event_id, reply.sender));
    }
    format!(
        "tail room={} event={} at={} sender={} form={} basis={}{} body={}",
        line.room,
        line.event_id,
        shown_ms(line.at_unix_ms),
        line.sender,
        line.form.name(),
        basis,
        extra,
        one_line(&line.body),
    )
}

fn one_line(text: &str) -> String {
    text.replace('\r', "\\r").replace('\n', "\\n")
}

fn shown_ms(ms: u64) -> String {
    DateTime::from_timestamp_millis(i64::try_from(ms).unwrap_or(i64::MAX))
        .map_or_else(|| ms.to_string(), |dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

fn utc_day(ms: u64) -> String {
    DateTime::from_timestamp_millis(i64::try_from(ms).unwrap_or(i64::MAX))
        .map_or_else(|| "1970-01-01".to_string(), |dt| dt.format("%Y-%m-%d").to_string())
}

fn write_state_atomic(path: &Path, state: &GateState) -> Result<()> {
    let json = serde_json::to_string_pretty(state)?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, json.as_bytes()).with_context(|| format!("failed to write {}", tmp.display()))?;
    restrict_state_file(&tmp)?;
    fs::rename(&tmp, path).with_context(|| format!("failed to rename {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn restrict_state_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to chmod 0600 {}", path.display()))
}

#[cfg(not(unix))]
fn restrict_state_file(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;
    use crate::chat_client::{
        Basis, ChatFetchReceipt, ChatFetchRequest, ChatOpenDirectReceipt, ChatPending, ChatSendReceipt, Form,
        ReplyLink,
    };

    struct MockChat {
        pending_replies: RefCell<VecDeque<Result<ChatPending>>>,
        send_replies: RefCell<VecDeque<Result<ChatSendReceipt>>>,
        open_replies: RefCell<VecDeque<Result<ChatOpenDirectReceipt>>>,
        acks: RefCell<Vec<u64>>,
        reads: RefCell<Vec<ChatRead>>,
        sent: RefCell<Vec<ChatSendRequest>>,
        opened: RefCell<Vec<ChatOpenDirectRequest>>,
    }

    impl MockChat {
        fn new() -> Self {
            Self {
                pending_replies: RefCell::new(VecDeque::new()),
                send_replies: RefCell::new(VecDeque::new()),
                open_replies: RefCell::new(VecDeque::new()),
                acks: RefCell::new(Vec::new()),
                reads: RefCell::new(Vec::new()),
                sent: RefCell::new(Vec::new()),
                opened: RefCell::new(Vec::new()),
            }
        }
    }

    impl Chat for MockChat {
        fn pending(&self, _after_seq: u64) -> Result<ChatPending> {
            self.pending_replies.borrow_mut().pop_front().expect("queued pending reply")
        }
        fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
            self.sent.borrow_mut().push(request.clone());
            self.send_replies.borrow_mut().pop_front().expect("queued send reply")
        }
        fn open_direct(&self, request: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
            self.opened.borrow_mut().push(request.clone());
            self.open_replies.borrow_mut().pop_front().expect("queued open_direct reply")
        }
        fn fetch(&self, _request: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
            anyhow::bail!("unused in chat_gate tests")
        }
        fn ack(&self, through_seq: u64) -> Result<()> {
            self.acks.borrow_mut().push(through_seq);
            Ok(())
        }
        fn read(&self, read: &ChatRead) -> Result<()> {
            self.reads.borrow_mut().push(read.clone());
            Ok(())
        }
    }

    fn cfg(dir: &Path, daily_cap: Option<u32>) -> Config {
        Config {
            instance: Slug("nibu".into()),
            state_dir: dir.to_path_buf(),
            minds: vec!["@nibu:gamecult.org".into(), "@eureka:gamecult.org".into()],
            operators: vec!["@meta:gamecult.org".into()],
            own_sender: "@nibu:gamecult.org".into(),
            daily_cap,
        }
    }

    fn delivery(seq: u64, room: &str, event_id: &str, sender: &str, at_unix_ms: u64, text: &str) -> ChatDelivery {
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
            basis: Some(Basis::Tag),
            form: Form::Message,
            reply_to: ReplyLink::Absent,
        }
    }

    #[test]
    fn chat_gate_enforces_key_pinning_room_moved_resend_backstop_and_daily_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockChat::new();
        let t0 = 1_765_000_000_000_u64;

        // 1. pending advances seen_event_id and records lines.
        mock.pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![delivery(1, "#swarm:gamecult.org", "$ev1", "@meta:gamecult.org", t0 + 1000, "hi")],
            tail: None,
            tail_gaps: vec![],
        }));
        let mut engine = Engine::open(cfg(dir.path(), Some(2)), mock, t0).unwrap();
        let p = engine.handle(Request::Pending { ack: true }, t0 + 1000).unwrap();
        assert_eq!(p.exit, 0);
        assert!(p.stdout.contains("$ev1"), "{}", p.stdout);
        assert_eq!(engine.chat.acks.borrow().as_slice(), &[1]);

        // 2. RoomMoved refuses say exit 1 with newer IDs and does NOT advance seen_event_id.
        engine.chat.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: None,
            refusal: Some(Refusal::RoomMoved),
            newer: vec!["$ev2".into(), "$ev3".into()],
        }));
        let moved = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("reply".into()), resend: None },
                t0 + 2000,
            )
            .unwrap();
        assert_eq!(moved.exit, 1);
        assert!(moved.stdout.contains("RoomMoved") && moved.stdout.contains("$ev2,$ev3"), "{}", moved.stdout);
        assert_eq!(
            engine.chat.sent.borrow().last().unwrap().basis,
            Some(SendBasis { seen_event_id: Some("$ev1".into()), since_unix_ms: t0 })
        );
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$ev1")
        );

        // tail displays $ev3 and advances seen_event_id.
        engine.chat.pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![],
            tail: Some(vec![TailLine {
                room: "#swarm:gamecult.org".into(),
                event_id: "$ev3".into(),
                at_unix_ms: t0 + 2500,
                sender: "@meta:gamecult.org".into(),
                form: Form::Message,
                basis: None,
                body: "later".into(),
                reply_to: ReplyLink::Absent,
            }]),
            tail_gaps: vec![],
        }));
        let tailed = engine.handle(Request::Tail { room: Some("#swarm:gamecult.org".into()) }, t0 + 2600).unwrap();
        assert_eq!(tailed.exit, 0);
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$ev3")
        );

        // 3. NoAnswer leaves unsettled 1800s pending_send blocking second say until --resend.
        engine.chat.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: None,
            refusal: Some(Refusal::SendFailed),
            newer: vec![],
        }));
        let no_ans = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("first try".into()), resend: None },
                t0 + 3000,
            )
            .unwrap();
        assert_eq!(no_ans.exit, 3);
        let pending_id = engine
            .state
            .rooms
            .get("#swarm:gamecult.org")
            .and_then(|r| r.pending_send.as_ref())
            .unwrap()
            .request_id
            .clone();

        // Second say inside 1800s is blocked.
        let blocked = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("second".into()), resend: None },
                t0 + 4000,
            )
            .unwrap();
        assert_eq!(blocked.exit, 1);
        assert!(blocked.stdout.contains("room_unsettled"), "{}", blocked.stdout);

        // --resend settles it and increments daily_says (1/2).
        engine.chat.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: pending_id.clone(),
            event_id: Some("$ev4".into()),
            refusal: None,
            newer: vec![],
        }));
        let resent = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: None, resend: Some(pending_id.clone()) },
                t0 + 5000,
            )
            .unwrap();
        assert_eq!(resent.exit, 0);
        assert!(resent.stdout.contains("$ev4"), "{}", resent.stdout);
        assert!(engine.chat.sent.borrow().last().unwrap().resend);

        // 4. 4 consecutive Mind lines inside 30m trigger MIND_RUN_BACKSTOP.
        // We already have $ev4 from @nibu at t0+5000 (1 Mind line). Add 3 more Mind lines in #swarm.
        engine.chat.pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![
                delivery(2, "#swarm:gamecult.org", "$ev5", "@eureka:gamecult.org", t0 + 6000, "m2"),
                delivery(3, "#swarm:gamecult.org", "$ev6", "@nibu:gamecult.org", t0 + 7000, "m3"),
                delivery(4, "#swarm:gamecult.org", "$ev7", "@eureka:gamecult.org", t0 + 8000, "m4"),
            ],
            tail: None,
            tail_gaps: vec![],
        }));
        let p2 = engine.handle(Request::Pending { ack: false }, t0 + 8500).unwrap();
        assert!(p2.stdout.contains("MIND_RUN_BACKSTOP"), "{}", p2.stdout);
        let backstopped = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("5th mind line".into()), resend: None },
                t0 + 9000,
            )
            .unwrap();
        assert_eq!(backstopped.exit, 1);
        assert!(backstopped.stdout.contains("mind_run_backstop"), "{}", backstopped.stdout);

        // 5. UTC daily cap (2/2) blocks both say (in another room) and open-direct.
        engine.chat.open_replies.borrow_mut().push_back(Ok(ChatOpenDirectReceipt {
            request_id: "od".into(),
            outcome: DirectOutcome::Opened,
            room_id: Some("!dm:gamecult.org".into()),
            event_id: Some("$dm1".into()),
        }));
        let dm_ok = engine
            .handle(
                Request::OpenDirect { user: "@meta:gamecult.org".into(), text: "hello".into() },
                t0 + 10_000,
            )
            .unwrap();
        assert_eq!(dm_ok.exit, 0);

        let say_capped = engine
            .handle(
                Request::Say { room: "#other:gamecult.org".into(), text: Some("over cap".into()), resend: None },
                t0 + 11_000,
            )
            .unwrap();
        assert_eq!(say_capped.exit, 1);
        assert!(say_capped.stdout.contains("daily_cap"), "{}", say_capped.stdout);

        let dm_capped = engine
            .handle(
                Request::OpenDirect { user: "@meta:gamecult.org".into(), text: "over cap".into() },
                t0 + 12_000,
            )
            .unwrap();
        assert_eq!(dm_capped.exit, 1);
        assert!(dm_capped.stdout.contains("daily_cap"), "{}", dm_capped.stdout);

        // 6. mark-read, ack, and status round-trip.
        let rd = engine
            .handle(
                Request::MarkRead { room: "!#swarm:gamecult.org:gamecult.org".into(), event: "$ev7".into(), at_unix_ms: t0 + 8000 },
                t0 + 12_100,
            )
            .unwrap();
        assert_eq!(rd.exit, 0);
        assert_eq!(engine.chat.reads.borrow().last().unwrap().persona, "nibu");

        let ak = engine.handle(Request::Ack { through: 4 }, t0 + 12_200).unwrap();
        assert_eq!(ak.exit, 0);
        assert_eq!(engine.state.after_seq, 4);

        let st = engine.handle(Request::Status, t0 + 12_300).unwrap();
        assert_eq!(st.exit, 0);
        assert!(st.stdout.contains("after_seq 4") && st.stdout.contains("daily_says 2/2"), "{}", st.stdout);

        // 7. Reloading from chat-gate.json preserves cursors & refuses wrong instance;
        //    next UTC day resets daily cap, and 30m silence resets MIND_RUN_BACKSTOP.
        let mut wrong_cfg = cfg(dir.path(), Some(2));
        wrong_cfg.instance = Slug("eureka".into());
        assert!(Engine::open(wrong_cfg, MockChat::new(), t0 + 13_000).is_err());

        let t_next_day = t0 + 24 * 3600 * 1000 + 1000;
        let mock2 = MockChat::new();
        mock2.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$ev8".into()),
            refusal: None,
            newer: vec![],
        }));
        let mut reloaded = Engine::open(cfg(dir.path(), Some(2)), mock2, t_next_day).unwrap();
        assert_eq!(reloaded.state.after_seq, 4);
        let after_silence = reloaded
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("after silence".into()), resend: None },
                t_next_day,
            )
            .unwrap();
        assert_eq!(after_silence.exit, 0, "{}", after_silence.stdout);

        // 8. Unsettled pending_send expires past 1800s allowing fresh say, while --resend refuses.
        reloaded.chat.send_replies.borrow_mut().push_back(Err(anyhow!("socket timeout")));
        let timed_out = reloaded
            .handle(
                Request::Say { room: "#exp:gamecult.org".into(), text: Some("lost".into()), resend: None },
                t_next_day + 1000,
            )
            .unwrap();
        assert_eq!(timed_out.exit, 3);
        let exp_id = reloaded
            .state
            .rooms
            .get("#exp:gamecult.org")
            .and_then(|r| r.pending_send.as_ref())
            .unwrap()
            .request_id
            .clone();
        let t_expired = t_next_day + 1000 + (UNSETTLED_WINDOW_S as u64) * 1000;
        let late_resend = reloaded
            .handle(
                Request::Say { room: "#exp:gamecult.org".into(), text: None, resend: Some(exp_id) },
                t_expired,
            )
            .unwrap();
        assert_eq!(late_resend.exit, 1);
        assert!(late_resend.stdout.contains("ResendUnknown"), "{}", late_resend.stdout);

        reloaded.chat.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$ev9".into()),
            refusal: None,
            newer: vec![],
        }));
        let fresh_after_exp = reloaded
            .handle(
                Request::Say { room: "#exp:gamecult.org".into(), text: Some("fresh".into()), resend: None },
                t_expired + 1,
            )
            .unwrap();
        assert_eq!(fresh_after_exp.exit, 0);
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_gate_forces_instance_persona_and_0600_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("gate.sock");
        let mock = MockChat::new();
        let t0 = 1_765_000_000_000_u64;
        mock.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$s1".into()),
            refusal: None,
            newer: vec![],
        }));
        let recorded_persona = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let recorded_clone = std::sync::Arc::clone(&recorded_persona);

        struct SpyChat(MockChat, std::sync::Arc<std::sync::Mutex<String>>);
        impl Chat for SpyChat {
            fn pending(&self, a: u64) -> Result<ChatPending> { self.0.pending(a) }
            fn send(&self, r: &ChatSendRequest) -> Result<ChatSendReceipt> {
                *self.1.lock().unwrap() = r.persona.clone();
                self.0.send(r)
            }
            fn open_direct(&self, r: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> { self.0.open_direct(r) }
            fn fetch(&self, r: &ChatFetchRequest) -> Result<ChatFetchReceipt> { self.0.fetch(r) }
            fn ack(&self, t: u64) -> Result<()> { self.0.ack(t) }
            fn read(&self, r: &ChatRead) -> Result<()> { self.0.read(r) }
        }

        let sock_srv = sock.clone();
        let state_dir = dir.path().join("state");
        let handle = std::thread::spawn(move || {
            socket::serve(cfg(&state_dir, None), SpyChat(mock, recorded_clone), &sock_srv, || t0, Some(1)).unwrap();
        });
        while !sock.exists() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let ans = call_socket(
            &sock,
            &Request::Say { room: "#swarm:gamecult.org".into(), text: Some("from sandbox".into()), resend: None },
        )
        .unwrap();
        assert_eq!(ans.exit, 0);
        assert!(ans.stdout.contains("Posted $s1"), "{}", ans.stdout);
        handle.join().unwrap();
        assert_eq!(recorded_persona.lock().unwrap().as_str(), "nibu");
    }
}
