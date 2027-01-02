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
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::DateTime;
use eureka_pipeline::{Label, Slug};
use serde::{Deserialize, Serialize};

use crate::chat_client::{
    Chat, ChatDelivery, ChatKickReceipt, ChatKickRequest, ChatOpenDirectReceipt,
    ChatOpenDirectRequest, ChatPending, ChatRead, ChatRedactReceipt, ChatRedactRequest,
    ChatSendReceipt, ChatSendRequest, DirectOutcome, KickOutcome, MouthRefused, Reading,
    RedactOutcome, Refusal, SendBasis, TailLine, event_id_shape, matrix_user_id, normalize_pose,
    reply_warnings,
};
use crate::heartbeat::{EXCHANGE_MINUTES, FactLine, MIND_RUN_BACKSTOP, line_facts};

/// Canonical state file inside `state_dir`.
pub const STATE_FILE: &str = "chat-gate.json";
/// Advisory exclusive instance lock file inside `state_dir`.
pub const INSTANCE_LOCK_FILE: &str = ".instance.lock";
/// How long an unsettled send stays open for `--resend` (seconds).
pub const UNSETTLED_WINDOW_S: i64 = 1800;

const UNSETTLED_WINDOW_MS: u64 = (UNSETTLED_WINDOW_S as u64) * 1000;
const FETCH_PENDING_MAX_PAGES: usize = 16;
const ROOM_LINES_CAP: usize = 32;
const EVENT_AUTHORS_CAP: usize = 512;
const MAX_MOD_REASON_BYTES: usize = 500;
const CONTEXT_DEDUPE_SKEW_MS: u64 = 5_000;
const MAX_LINE_BYTES: u64 = 1024 * 1024;
const MAX_POLL_INBOX_LINE_BYTES: usize = (MAX_LINE_BYTES as usize) - 1;

/// Host gate / engine configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub instance: Slug,
    pub state_dir: PathBuf,
    pub minds: Vec<String>,
    pub operators: Vec<String>,
    pub own_sender: String,
    pub daily_cap: Option<u32>,
    pub mod_rooms: Vec<String>,
    pub mod_audit_room: Option<String>,
    pub protected_users: Vec<String>,
    pub daily_mod_cap: Option<u32>,
}

/// One client operation sent to `Engine` (either directly or over the Unix gate socket).
/// Intentionally carries no `persona` field: the host engine owns `config.instance`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Pending { ack: bool },
    Tail { room: Option<String> },
    Say {
        room: String,
        text: Option<String>,
        resend: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pose: Option<String>,
    },
    Ack { through: u64 },
    MarkRead { room: String, event: String, at_unix_ms: u64 },
    OpenDirect {
        user: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pose: Option<String>,
    },
    Redact { room: String, event: String, reason: String },
    Kick { room: String, user: String, reason: String },
    PollInbox {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation_id: Option<String>,
    },
    Status {},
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
    daily_mod_actions: DailySays,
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
    #[serde(default)]
    event_authors: Vec<EventAuthor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct EventAuthor {
    event_id: String,
    sender: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingSend {
    request_id: String,
    text: String,
    basis: Option<SendBasis>,
    started_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pose: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RecordedLine {
    event_id: String,
    sender: String,
    at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_send: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StagedNotices {
    notice_ids: Vec<Label>,
    matched_tail: Vec<TailLine>,
    gapped_rooms: BTreeSet<String>,
    batch_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TurnInbox {
    conversation_id: Option<String>,
    initial_matrix_ids: BTreeSet<String>,
    initial_matrix_max_seq: u64,
    initial_notice_ids: BTreeSet<Label>,
    staged_matrix: Vec<ChatDelivery>,
    delivered_matrix: Vec<ChatDelivery>,
    non_waking_matrix: Vec<(u64, String)>,
    staged_notices: Option<StagedNotices>,
    delivered_notice_ids: Vec<Label>,
    flush_requested: bool,
    flush_injected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TurnSummary {
    pub(crate) handled_matrix_ids: Vec<String>,
    pub(crate) safe_ack_seq: u64,
    pub(crate) delivered_notice_ids: Vec<Label>,
    pub(crate) flush_injected: bool,
    pub(crate) had_undelivered_staged: bool,
}

/// Exclusive non-blocking advisory lock over `<state_dir>/.instance.lock`.
///
/// Held for the lifetime of an instance process (`mind-face`, `mind-chat gate`,
/// or direct-mode `mind-chat`). Released automatically when dropped or when the
/// process exits; the lock file itself is intentionally never unlinked to avoid
/// inode replacement races.
pub struct InstanceLock {
    #[cfg(unix)]
    _file: fs::File,
}

/// Acquires an exclusive non-blocking advisory lock (`flock(LOCK_EX | LOCK_NB)`)
/// on `<state_dir>/.instance.lock`, failing fast if another instance holds it.
pub fn acquire_instance_lock(state_dir: &Path) -> Result<InstanceLock> {
    fs::create_dir_all(state_dir)
        .with_context(|| format!("failed to create state dir {}", state_dir.display()))?;
    let lock_path = state_dir.join(INSTANCE_LOCK_FILE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&lock_path)
            .with_context(|| format!("failed to open instance lock {}", lock_path.display()))?;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(InstanceLock { _file: file }),
            Err(rustix::io::Errno::WOULDBLOCK) => {
                bail!(
                    "another instance already holds lock {} (refusing split-brain startup)",
                    lock_path.display()
                );
            }
            Err(err) => Err(err).with_context(|| {
                format!("failed to acquire exclusive lock on {}", lock_path.display())
            }),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = lock_path;
        Ok(InstanceLock {})
    }
}

/// Stateful host gate engine driving a `Chat` mouth.
pub struct Engine<C: Chat> {
    config: Config,
    chat_link: Arc<Mutex<C>>,
    state_path: PathBuf,
    state: GateState,
    warned_replies: BTreeSet<String>,
    client_shown: BTreeSet<String>,
    gapped_notice_rooms: BTreeSet<String>,
    host_owns_ack: bool,
    turn_inbox: Option<TurnInbox>,
    in_flight_says: BTreeMap<String, u32>,
    in_flight_mod_actions: BTreeMap<String, u32>,
    in_flight_request_ids: BTreeSet<String>,
}

impl<C: Chat> Engine<C> {
    /// Opens (or initializes) `<state_dir>/chat-gate.json` for `config.instance`.
    pub fn open(config: Config, chat: C, now_ms: u64) -> Result<Self> {
        config.instance.validate_slug().map_err(|refusal| anyhow!("invalid instance slug: {refusal:?}"))?;
        ensure!(!config.own_sender.trim().is_empty(), "own-sender must not be empty");
        if let Some(ref audit) = config.mod_audit_room {
            ensure!(
                !config.mod_rooms.iter().any(|r| r.eq_ignore_ascii_case(audit)),
                "mod_audit_room {audit} must not overlap mod_rooms"
            );
        }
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
                daily_mod_actions: DailySays { utc_day: utc_day(now_ms), count: 0 },
                aliases: BTreeMap::new(),
                rooms: BTreeMap::new(),
            };
            write_state_atomic(&state_path, &fresh)?;
            fresh
        };
        Ok(Self {
            config,
            chat_link: Arc::new(Mutex::new(chat)),
            state_path,
            state,
            warned_replies: BTreeSet::new(),
            client_shown: BTreeSet::new(),
            gapped_notice_rooms: BTreeSet::new(),
            host_owns_ack: false,
            turn_inbox: None,
            in_flight_says: BTreeMap::new(),
            in_flight_mod_actions: BTreeMap::new(),
            in_flight_request_ids: BTreeSet::new(),
        })
    }

    #[cfg(test)]
    fn chat(&self) -> std::sync::MutexGuard<'_, C> {
        self.chat_link.lock().unwrap()
    }

    pub(crate) fn set_host_owns_ack(&mut self, host_owns_ack: bool) {
        self.host_owns_ack = host_owns_ack;
    }

    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    /// Reads pending deliveries from the mouth starting at the persisted `after_seq`
    /// cursor, paginating up to `FETCH_PENDING_MAX_PAGES` pages.
    #[cfg(test)]
    pub(crate) fn fetch_pending(&self) -> Result<ChatPending> {
        let chat = self
            .chat_link
            .lock()
            .map_err(|_| anyhow!("chat link lock poisoned"))?;
        fetch_pending_pages(&*chat, self.state.after_seq, &self.config.instance.0)
    }

    /// Records `deliveries` into room history (for `MIND_RUN_BACKSTOP` and aliases)
    /// and advances `seen_event_id` only when `shown` is true.
    pub(crate) fn record_deliveries(&mut self, deliveries: &[ChatDelivery], shown: bool) -> Result<()> {
        if deliveries.is_empty() {
            return Ok(());
        }
        let mut next_state = self.state.clone();
        let advanced_rooms = apply_deliveries(&mut next_state, deliveries, shown);
        write_state_atomic(&self.state_path, &next_state)?;
        self.state = next_state;
        if shown {
            self.prune_gapped_rooms(advanced_rooms);
        }
        Ok(())
    }

    /// Advances and persists the mouth ack cursor through `through`.
    #[cfg(test)]
    pub(crate) fn ack_through(&mut self, through: u64) -> Result<()> {
        if through <= self.state.after_seq {
            return Ok(());
        }
        {
            let chat = self
                .chat_link
                .lock()
                .map_err(|_| anyhow!("chat link lock poisoned"))?;
            chat.ack(through)?;
        }
        self.state.after_seq = through;
        write_state_atomic(&self.state_path, &self.state)
    }

    /// Drains event IDs displayed to sandboxed clients via `mind-chat pending`/`tail`.
    pub(crate) fn take_client_shown(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.client_shown)
    }

    /// Discards tracked `client_shown` event IDs without marking them handled.
    pub(crate) fn discard_client_shown(&mut self) {
        self.client_shown.clear();
    }

    /// Host-only: records tail lines into room history and advances `seen_event_id`
    /// so a proactive notice turn can speak without a spurious `RoomMoved`.
    pub(crate) fn record_tail_lines(&mut self, lines: &[&TailLine]) -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let mut next_state = self.state.clone();
        let advanced_rooms = apply_tail_lines(&mut next_state, lines);
        write_state_atomic(&self.state_path, &next_state)?;
        self.state = next_state;
        self.prune_gapped_rooms(advanced_rooms);
        Ok(())
    }

    /// Host-only: authorizes `say` to omit `SendBasis` for target rooms that had
    /// a `tail_gap` with zero tail lines during the current notice turn.
    pub(crate) fn set_gapped_notice_rooms(&mut self, rooms: BTreeSet<String>) {
        self.gapped_notice_rooms = rooms
            .into_iter()
            .map(|room| self.canonical_room(&room))
            .collect();
    }

    /// Host-only: clears temporary gapped notice room authorization after a turn.
    pub(crate) fn clear_gapped_notice_rooms(&mut self) {
        self.gapped_notice_rooms.clear();
    }

    fn prune_gapped_rooms(&mut self, rooms: impl IntoIterator<Item = String>) -> BTreeSet<String> {
        let mut pruned = BTreeSet::new();
        for room in rooms {
            let canonical = self.canonical_room(&room);
            pruned.insert(room);
            pruned.insert(canonical);
        }
        if !pruned.is_empty() && !self.gapped_notice_rooms.is_empty() {
            let state = &self.state;
            self.gapped_notice_rooms.retain(|entry| {
                !pruned.contains(entry) && !pruned.contains(&canonical_room_in(state, entry))
            });
        }
        pruned
    }

    pub(crate) fn begin_turn(
        &mut self,
        conversation_id: Option<String>,
        initial_matrix_ids: BTreeSet<String>,
        initial_matrix_max_seq: u64,
        initial_notice_ids: BTreeSet<Label>,
    ) {
        self.turn_inbox = Some(TurnInbox {
            conversation_id: conversation_id.filter(|s| !s.is_empty()),
            initial_matrix_ids,
            initial_matrix_max_seq,
            initial_notice_ids,
            staged_matrix: Vec::new(),
            delivered_matrix: Vec::new(),
            non_waking_matrix: Vec::new(),
            staged_notices: None,
            delivered_notice_ids: Vec::new(),
            flush_requested: false,
            flush_injected: false,
        });
    }

    pub(crate) fn set_turn_conversation_id(&mut self, cid: String) {
        if !cid.is_empty()
            && let Some(turn) = &mut self.turn_inbox
        {
            turn.conversation_id = Some(cid);
        }
    }

    pub(crate) fn in_flight_matrix_ids(&self) -> BTreeSet<String> {
        let mut ids: BTreeSet<String> = self.client_shown.iter().cloned().collect();
        if let Some(turn) = &self.turn_inbox {
            ids.extend(turn.initial_matrix_ids.iter().cloned());
            ids.extend(turn.staged_matrix.iter().map(|d| d.event_id.clone()));
            ids.extend(turn.delivered_matrix.iter().map(|d| d.event_id.clone()));
            ids.extend(turn.non_waking_matrix.iter().map(|(_, id)| id.clone()));
        }
        ids
    }

    pub(crate) fn in_flight_notice_ids(&self) -> BTreeSet<Label> {
        let mut ids = BTreeSet::new();
        if let Some(turn) = &self.turn_inbox {
            ids.extend(turn.initial_notice_ids.iter().cloned());
            if let Some(staged) = &turn.staged_notices {
                ids.extend(staged.notice_ids.iter().cloned());
            }
            ids.extend(turn.delivered_notice_ids.iter().cloned());
        }
        ids
    }

    pub(crate) fn stage_mid_turn_matrix(&mut self, deliveries: Vec<ChatDelivery>) {
        let in_flight = self.in_flight_matrix_ids();
        let Some(turn) = &mut self.turn_inbox else {
            return;
        };
        let mut seen = BTreeSet::new();
        for d in deliveries {
            if !in_flight.contains(&d.event_id) && seen.insert(d.event_id.clone()) {
                turn.staged_matrix.push(d);
            }
        }
        turn.staged_matrix.sort_by_key(|d| d.seq);
    }

    pub(crate) fn record_mid_turn_non_waking(&mut self, deliveries: &[ChatDelivery]) -> Result<()> {
        let in_flight = self.in_flight_matrix_ids();
        let mut seen = BTreeSet::new();
        let fresh: Vec<ChatDelivery> = deliveries
            .iter()
            .filter(|d| !in_flight.contains(&d.event_id) && seen.insert(d.event_id.clone()))
            .cloned()
            .collect();
        if fresh.is_empty() {
            return Ok(());
        }
        self.record_deliveries(&fresh, false)?;
        if let Some(turn) = &mut self.turn_inbox {
            for d in fresh {
                turn.non_waking_matrix.push((d.seq, d.event_id));
            }
        }
        Ok(())
    }

    pub(crate) fn stage_mid_turn_notices(
        &mut self,
        notice_ids: Vec<Label>,
        matched_tail: Vec<TailLine>,
        gapped_rooms: BTreeSet<String>,
        batch_text: String,
    ) {
        let in_flight = self.in_flight_notice_ids();
        let fresh_ids: Vec<Label> = notice_ids
            .into_iter()
            .filter(|id| !in_flight.contains(id))
            .collect();
        if fresh_ids.is_empty() {
            return;
        }
        let Some(turn) = &mut self.turn_inbox else {
            return;
        };
        let state = &self.state;
        if let Some(existing) = &mut turn.staged_notices {
            for id in fresh_ids {
                if !existing.notice_ids.contains(&id) {
                    existing.notice_ids.push(id);
                }
            }
            for line in matched_tail {
                if !existing
                    .matched_tail
                    .iter()
                    .any(|held| held.room == line.room && held.event_id == line.event_id)
                {
                    existing.matched_tail.push(line);
                }
            }
            existing.gapped_rooms.extend(gapped_rooms);
            let tail_rooms: BTreeSet<String> = existing
                .matched_tail
                .iter()
                .map(|line| canonical_room_in(state, &line.room))
                .collect();
            existing
                .gapped_rooms
                .retain(|room| !tail_rooms.contains(&canonical_room_in(state, room)));
            if !batch_text.is_empty() {
                if !existing.batch_text.is_empty() {
                    existing.batch_text.push('\n');
                }
                existing.batch_text.push_str(&batch_text);
            }
        } else {
            let tail_rooms: BTreeSet<String> = matched_tail
                .iter()
                .map(|line| canonical_room_in(state, &line.room))
                .collect();
            let gapped_rooms = gapped_rooms
                .into_iter()
                .filter(|room| !tail_rooms.contains(&canonical_room_in(state, room)))
                .collect();
            turn.staged_notices = Some(StagedNotices {
                notice_ids: fresh_ids,
                matched_tail,
                gapped_rooms,
                batch_text,
            });
        }
    }

    pub(crate) fn request_mid_turn_flush(&mut self) {
        if let Some(turn) = &mut self.turn_inbox
            && !turn.flush_injected
        {
            turn.flush_requested = true;
        }
    }

    pub(crate) fn finish_turn(&mut self) -> TurnSummary {
        self.clear_gapped_notice_rooms();
        let Some(turn) = self.turn_inbox.take() else {
            return TurnSummary::default();
        };

        let mut undelivered_matrix = Vec::new();
        let mut shown_staged = Vec::new();
        for d in turn.staged_matrix {
            if self.client_shown.contains(&d.event_id) {
                shown_staged.push(d);
            } else {
                undelivered_matrix.push(d);
            }
        }
        let first_undelivered_seq = undelivered_matrix.iter().map(|d| d.seq).min();
        let allow = |seq: u64| first_undelivered_seq.is_none_or(|floor| seq < floor);

        let mut safe_ack_seq = if allow(turn.initial_matrix_max_seq) {
            turn.initial_matrix_max_seq
        } else {
            0
        };
        let mut handled_matrix_ids = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut push_id = |id: String| {
            if seen_ids.insert(id.clone()) {
                handled_matrix_ids.push(id);
            }
        };

        for id in turn.initial_matrix_ids {
            push_id(id);
        }
        for d in turn.delivered_matrix {
            if allow(d.seq) {
                safe_ack_seq = safe_ack_seq.max(d.seq);
                push_id(d.event_id);
            }
        }
        for (seq, id) in turn.non_waking_matrix {
            if allow(seq) {
                safe_ack_seq = safe_ack_seq.max(seq);
                push_id(id);
            }
        }
        for d in shown_staged {
            if allow(d.seq) {
                safe_ack_seq = safe_ack_seq.max(d.seq);
                push_id(d.event_id);
            }
        }

        let had_undelivered_staged = !undelivered_matrix.is_empty() || turn.staged_notices.is_some();
        TurnSummary {
            handled_matrix_ids,
            safe_ack_seq,
            delivered_notice_ids: turn.delivered_notice_ids,
            flush_injected: turn.flush_injected,
            had_undelivered_staged,
        }
    }

    /// Executes one gate request against the mouth and updates state atomically.
    pub fn handle(&mut self, request: Request, now_ms: u64) -> Result<Answer> {
        let (plan, reservation) = self.prepare_request(request, now_ms)?;
        if let GateIoPlan::Done(answer) = plan {
            self.release_reservation(reservation);
            return Ok(answer);
        }
        let chat = Arc::clone(&self.chat_link);
        let io_res = execute_gate_io(&chat, plan);
        self.release_reservation(reservation);
        self.commit_io_result(io_res?)
    }

    fn reserve_say(&mut self, day: String, req_id: Option<String>) -> InFlightReservation {
        *self.in_flight_says.entry(day.clone()).or_insert(0) += 1;
        if let Some(ref id) = req_id {
            self.in_flight_request_ids.insert(id.clone());
        }
        InFlightReservation { say_day: Some(day), mod_day: None, req_id }
    }

    fn reserve_mod(&mut self, day: String) -> InFlightReservation {
        *self.in_flight_mod_actions.entry(day.clone()).or_insert(0) += 1;
        InFlightReservation { say_day: None, mod_day: Some(day), req_id: None }
    }

    fn release_reservation(&mut self, reservation: InFlightReservation) {
        if let Some(day) = reservation.say_day
            && let Some(count) = self.in_flight_says.get_mut(&day)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.in_flight_says.remove(&day);
            }
        }
        if let Some(day) = reservation.mod_day
            && let Some(count) = self.in_flight_mod_actions.get_mut(&day)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.in_flight_mod_actions.remove(&day);
            }
        }
        if let Some(req_id) = reservation.req_id {
            self.in_flight_request_ids.remove(&req_id);
        }
    }

    fn prepare_request(&mut self, request: Request, now_ms: u64) -> Result<(GateIoPlan, InFlightReservation)> {
        match request {
            Request::Pending { ack } => Ok((self.prepare_pending(ack), InFlightReservation::default())),
            Request::Tail { room } => Ok((self.prepare_tail(room), InFlightReservation::default())),
            Request::Say { room, text, resend, pose } => self.prepare_say(room, text, resend, pose, now_ms),
            Request::Ack { through } => Ok((self.prepare_ack(through), InFlightReservation::default())),
            Request::MarkRead { room, event, at_unix_ms } => {
                Ok((self.prepare_mark_read(room, event, at_unix_ms), InFlightReservation::default()))
            }
            Request::OpenDirect { user, text, pose } => self.prepare_open_direct(user, text, pose, now_ms),
            Request::Redact { room, event, reason } => self.prepare_redact(room, event, reason, now_ms),
            Request::Kick { room, user, reason } => self.prepare_kick(room, user, reason, now_ms),
            Request::PollInbox { conversation_id } => {
                Ok((GateIoPlan::Done(self.poll_inbox(conversation_id)?), InFlightReservation::default()))
            }
            Request::Status {} => {
                Ok((GateIoPlan::Done(Answer::ok(self.render_status(now_ms))), InFlightReservation::default()))
            }
        }
    }

    fn commit_io_result(&mut self, result: GateIoResult) -> Result<Answer> {
        match result {
            GateIoResult::Done(answer) => Ok(answer),
            GateIoResult::Pending { pending, acked_seq, ack_err } => {
                self.commit_pending(pending, acked_seq, ack_err)
            }
            GateIoResult::Tail { room_filter, pending } => self.commit_tail(room_filter, pending),
            GateIoResult::Say { room_key, req_id, is_resend, now_ms, res } => {
                self.commit_say(&room_key, &req_id, is_resend, now_ms, res)
            }
            GateIoResult::Ack { through, res } => self.commit_ack(through, res),
            GateIoResult::MarkRead { room, event, res } => match res {
                Ok(()) => Ok(Answer::ok(format!("Read {room} {event}"))),
                Err(err) => Ok(mouth_error_answer(&err)),
            },
            GateIoResult::OpenDirect { now_ms, res } => self.commit_open_direct(now_ms, res),
            GateIoResult::Redact { now_ms, res } => self.commit_redact(now_ms, res),
            GateIoResult::Kick { user, now_ms, res } => self.commit_kick(&user, now_ms, res),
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

    fn prepare_pending(&self, ack: bool) -> GateIoPlan {
        if ack && (self.host_owns_ack || self.turn_inbox.is_some()) {
            return GateIoPlan::Done(Answer::refused("Refused host_owns_ack"));
        }
        GateIoPlan::Pending {
            ack,
            after_seq: self.state.after_seq,
            instance: self.config.instance.0.clone(),
        }
    }

    fn commit_pending(
        &mut self,
        pending_res: Result<ChatPending>,
        acked_seq: Option<u64>,
        ack_err: Option<anyhow::Error>,
    ) -> Result<Answer> {
        let mut pending = match pending_res {
            Ok(pending) => pending,
            Err(err) => return Ok(mouth_error_answer(&err)),
        };
        if pending.persona != self.config.instance.0 {
            return Ok(Answer::refused(format!(
                "Refused PersonaMismatch: mouth answered for {}, expected {}",
                pending.persona, self.config.instance.0
            )));
        }
        if let Some(err) = ack_err {
            return Ok(mouth_error_answer(&err));
        }

        if let Some(turn) = &self.turn_inbox {
            let suppress: BTreeSet<&str> = turn
                .initial_matrix_ids
                .iter()
                .map(String::as_str)
                .chain(turn.delivered_matrix.iter().map(|d| d.event_id.as_str()))
                .collect();
            pending.deliveries.retain(|d| !suppress.contains(d.event_id.as_str()));
        }

        let mut lines = Vec::new();
        for warning in reply_warnings(&pending, &mut self.warned_replies) {
            lines.push(format!("warning {warning}"));
        }

        let minds = self.all_minds();
        let window_ms = u64::try_from(EXCHANGE_MINUTES * 60_000).unwrap_or(0);
        let fact_lines: Vec<FactLine<'_>> = collect_delivery_fact_lines(&pending.deliveries)
            .into_iter()
            .filter(|line| !is_minds_coordination_room(&self.canonical_room(line.room)))
            .collect();
        let facts = line_facts(&fact_lines, &self.config.own_sender, &minds, &[], window_ms);
        let batch_hit_backstop = facts.iter().any(|fact| fact.mind_run >= MIND_RUN_BACKSTOP);

        let mut touched_rooms = BTreeSet::new();
        let mut advanced_rooms = Vec::new();
        for delivery in &pending.deliveries {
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
                        local_send: false,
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
                    local_send: false,
                },
                false,
            );
            if advance_seen(room, &delivery.event_id, delivery.at_unix_ms) {
                advanced_rooms.push(delivery.room_alias.clone());
                advanced_rooms.push(delivery.room_id.clone());
            }
            self.client_shown.insert(delivery.event_id.clone());
            lines.push(format_delivery(delivery));
        }

        if pending.deliveries.is_empty() {
            lines.push("none".to_string());
        }
        for gap in &pending.tail_gaps {
            lines.push(format!("tail_gap {gap}"));
        }
        let trailing_hit_backstop = touched_rooms.iter().any(|room_key| {
            if is_minds_coordination_room(&self.canonical_room(room_key)) {
                return false;
            }
            let Some(room) = self.state.rooms.get(room_key) else { return false };
            let last_at = room.lines.last().map(|line| line.at_unix_ms).unwrap_or(0);
            trailing_mind_run(room, room_key, &self.config.own_sender, &minds, last_at) >= MIND_RUN_BACKSTOP
        });
        if batch_hit_backstop || trailing_hit_backstop {
            lines.push(format!("backstop: MIND_RUN_BACKSTOP ({MIND_RUN_BACKSTOP}) reached"));
        }

        if let Some(max_seq) = acked_seq {
            self.state.after_seq = self.state.after_seq.max(max_seq);
            lines.push(format!("acked {max_seq}"));
        }
        write_state_atomic(&self.state_path, &self.state)?;
        self.prune_gapped_rooms(advanced_rooms);
        Ok(Answer::ok(lines.join("\n")))
    }

    fn prepare_tail(&self, room_filter: Option<String>) -> GateIoPlan {
        if let Some(ref room) = room_filter
            && room.trim().is_empty()
        {
            return GateIoPlan::Done(Answer::invalid("InvalidInput: --room must not be blank"));
        }
        GateIoPlan::Tail { room_filter, after_seq: self.state.after_seq }
    }

    fn commit_tail(&mut self, room_filter: Option<String>, pending_res: Result<ChatPending>) -> Result<Answer> {
        let pending = match pending_res {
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
        let mut advanced_rooms = Vec::new();
        let tail_entries = pending.tail.unwrap_or_default();
        for entry in &tail_entries {
            let room_key = canonical_room_in(&self.state, &entry.room);
            if let Some(ref filter) = canonical_filter
                && &room_key != filter
                && room_filter.as_deref() != Some(entry.room.as_str())
            {
                continue;
            }
            let room = self.state.rooms.entry(room_key.clone()).or_default();
            record_line(
                room,
                RecordedLine {
                    event_id: entry.event_id.clone(),
                    sender: entry.sender.clone(),
                    at_unix_ms: entry.at_unix_ms,
                    local_send: false,
                },
                false,
            );
            if advance_seen(room, &entry.event_id, entry.at_unix_ms) {
                advanced_rooms.push(entry.room.clone());
                advanced_rooms.push(room_key);
            }
            self.client_shown.insert(entry.event_id.clone());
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
        self.prune_gapped_rooms(advanced_rooms);
        Ok(Answer::ok(lines.join("\n")))
    }

    fn prepare_say(&mut self, room_arg: String, text: Option<String>, resend: Option<String>, pose: Option<String>, now_ms: u64) -> Result<(GateIoPlan, InFlightReservation)> {
        let room_arg = room_arg.trim().to_string();
        if room_arg.is_empty() {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --room must not be blank")), InFlightReservation::default()));
        }
        if text.is_some() == resend.is_some() {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: pass exactly one of --text or --resend")), InFlightReservation::default()));
        }
        if resend.is_some() && pose.is_some() {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --pose cannot be combined with --resend")), InFlightReservation::default()));
        }
        let normalized_pose = match pose {
            Some(raw) => match normalize_pose(&raw) {
                Some(slug) => Some(slug),
                None => return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --pose must be a lowercase pose slug (e.g. happy, thinking, hood-smug)")), InFlightReservation::default())),
            },
            None => None,
        };

        let room_key = self.canonical_room(&room_arg);
        let is_resend = resend.is_some();
        let send_request = if let Some(resend_id) = resend {
            if self.in_flight_request_ids.contains(&resend_id) {
                return Ok((
                    GateIoPlan::Done(Answer::refused(format!(
                        "Refused room_unsettled: pending send {resend_id} is already in flight for {room_arg}"
                    ))),
                    InFlightReservation::default(),
                ));
            }
            let pending = match self.state.rooms.get(&room_key).and_then(|r| r.pending_send.clone()) {
                Some(pending) => pending,
                None => {
                    return Ok((
                        GateIoPlan::Done(Answer::refused(format!(
                            "Refused ResendUnknown: no unsettled pending send for {room_arg}"
                        ))),
                        InFlightReservation::default(),
                    ));
                }
            };
            if pending.request_id != resend_id {
                return Ok((
                    GateIoPlan::Done(Answer::refused(format!(
                        "Refused ResendUnknown: unsettled pending send is {} not {resend_id}",
                        pending.request_id
                    ))),
                    InFlightReservation::default(),
                ));
            }
            if now_ms.saturating_sub(pending.started_unix_ms) >= UNSETTLED_WINDOW_MS {
                if let Some(room) = self.state.rooms.get_mut(&room_key) {
                    room.pending_send = None;
                }
                write_state_atomic(&self.state_path, &self.state)?;
                return Ok((
                    GateIoPlan::Done(Answer::refused(format!(
                        "Refused ResendUnknown: pending send {resend_id} exceeded {UNSETTLED_WINDOW_S}s window"
                    ))),
                    InFlightReservation::default(),
                ));
            }
            ChatSendRequest {
                request_id: pending.request_id,
                persona: self.config.instance.0.clone(),
                room_alias: room_arg.clone(),
                text: pending.text,
                basis: pending.basis,
                resend: true,
                pose: pending.pose,
            }
        } else {
            let text = text.unwrap_or_default();
            if text.trim().is_empty() {
                return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --text must not be blank")), InFlightReservation::default()));
            }
            if let Some(existing) = self.state.rooms.get(&room_key).and_then(|r| r.pending_send.clone()) {
                if self.in_flight_request_ids.contains(&existing.request_id) {
                    return Ok((
                        GateIoPlan::Done(Answer::refused(format!(
                            "Refused room_unsettled: pending send {} is already in flight for {room_arg}",
                            existing.request_id
                        ))),
                        InFlightReservation::default(),
                    ));
                }
                if now_ms.saturating_sub(existing.started_unix_ms) < UNSETTLED_WINDOW_MS {
                    return Ok((
                        GateIoPlan::Done(Answer::refused(format!(
                            "Refused room_unsettled: pending send {} is unsettled for {room_arg}; retry with --resend {}",
                            existing.request_id, existing.request_id
                        ))),
                        InFlightReservation::default(),
                    ));
                }
                if let Some(room) = self.state.rooms.get_mut(&room_key) {
                    room.pending_send = None;
                }
                write_state_atomic(&self.state_path, &self.state)?;
            }

            if let Some(refused) = self.check_daily_cap(now_ms) {
                return Ok((GateIoPlan::Done(refused), InFlightReservation::default()));
            }

            let is_mod_audit = self
                .config
                .mod_audit_room
                .as_deref()
                .is_some_and(|audit| audit.eq_ignore_ascii_case(&room_key));
            if !is_mod_audit && !is_minds_coordination_room(&room_key) {
                let minds = self.all_minds();
                if let Some(room) = self.state.rooms.get(&room_key) {
                    let run = trailing_mind_run(room, &room_key, &self.config.own_sender, &minds, now_ms);
                    if run >= MIND_RUN_BACKSTOP {
                        return Ok((
                            GateIoPlan::Done(Answer::refused(format!(
                                "Refused mind_run_backstop: {run} consecutive Mind lines in {room_arg} within {EXCHANGE_MINUTES}m"
                            ))),
                            InFlightReservation::default(),
                        ));
                    }
                }
            }

            let request_id = format!("mc-{now_ms}-{}", self.state.next_send_seq);
            self.state.next_send_seq += 1;
            let basis = if is_mod_audit || self.gapped_notice_rooms.contains(&room_key) {
                None
            } else {
                let seen_event_id = self.state.rooms.get(&room_key).and_then(|r| r.seen_event_id.clone());
                Some(SendBasis { seen_event_id, since_unix_ms: self.state.since_unix_ms })
            };
            let pending = PendingSend {
                request_id: request_id.clone(),
                text: text.clone(),
                basis: basis.clone(),
                started_unix_ms: now_ms,
                pose: normalized_pose.clone(),
            };
            self.state.rooms.entry(room_key.clone()).or_default().pending_send = Some(pending);
            write_state_atomic(&self.state_path, &self.state)?;

            ChatSendRequest {
                request_id,
                persona: self.config.instance.0.clone(),
                room_alias: room_arg.clone(),
                text,
                basis,
                resend: false,
                pose: normalized_pose,
            }
        };

        let reservation = self.reserve_say(utc_day(now_ms), Some(send_request.request_id.clone()));
        Ok((GateIoPlan::Say { room_key, is_resend, request: send_request, now_ms }, reservation))
    }

    fn commit_say(
        &mut self,
        room_key: &str,
        req_id: &str,
        is_resend: bool,
        now_ms: u64,
        res: Result<ChatSendReceipt>,
    ) -> Result<Answer> {
        match res {
            Ok(receipt) => match (receipt.event_id, receipt.refusal) {
                (_, Some(refusal)) => self.settle_send_refusal(room_key, req_id, is_resend, refusal, &receipt.newer),
                (Some(event_id), None) => {
                    let room = self.state.rooms.entry(room_key.to_string()).or_default();
                    let settled_pending = room.pending_send.as_ref().is_some_and(|p| p.request_id == req_id);
                    if settled_pending {
                        room.pending_send = None;
                    }
                    record_line(
                        room,
                        RecordedLine {
                            event_id: event_id.clone(),
                            sender: self.config.own_sender.clone(),
                            at_unix_ms: now_ms,
                            local_send: true,
                        },
                        false,
                    );
                    if settled_pending {
                        self.increment_daily_says(now_ms);
                    }
                    write_state_atomic(&self.state_path, &self.state)?;
                    Ok(Answer::ok(format!("Posted {event_id} request_id={req_id}")))
                }
                (None, None) => {
                    if let Some(room) = self.state.rooms.get_mut(room_key)
                        && room.pending_send.as_ref().is_some_and(|p| p.request_id == req_id)
                    {
                        room.pending_send = None;
                    }
                    write_state_atomic(&self.state_path, &self.state)?;
                    let reason = if is_resend { "ResendUnknown" } else { "NotSent" };
                    Ok(Answer::refused(format!("Refused {reason}")))
                }
            },
            Err(err) => {
                if let Some(MouthRefused(refusal)) = err.downcast_ref::<MouthRefused>() {
                    self.settle_send_refusal(room_key, req_id, is_resend, *refusal, &[])
                } else {
                    Ok(Answer::unavailable(format!(
                        "Unavailable: {err:#}; retry with --resend {req_id}"
                    )))
                }
            }
        }
    }

    fn settle_send_refusal(
        &mut self,
        room_key: &str,
        req_id: &str,
        is_resend: bool,
        refusal: Refusal,
        newer: &[String],
    ) -> Result<Answer> {
        match (refusal.reading(is_resend), is_resend) {
            (Reading::NoAnswer, _) | (Reading::NotSent, true) => Ok(Answer::unavailable(format!(
                "Unavailable: {} on {req_id}; retry with --resend {req_id}",
                refusal.name()
            ))),
            (Reading::NotSent, false) | (Reading::Unknown | Reading::Declined, _) => {
                if let Some(room) = self.state.rooms.get_mut(room_key)
                    && room.pending_send.as_ref().is_some_and(|p| p.request_id == req_id)
                {
                    room.pending_send = None;
                }
                write_state_atomic(&self.state_path, &self.state)?;
                if refusal == Refusal::RoomMoved {
                    let newer_str = if newer.is_empty() { "-".to_string() } else { newer.join(",") };
                    Ok(Answer::refused(format!("Refused RoomMoved newer={newer_str}")))
                } else {
                    Ok(Answer::refused(format!("Refused {}", refusal.name())))
                }
            }
        }
    }

    fn prepare_ack(&self, through: u64) -> GateIoPlan {
        if self.host_owns_ack || self.turn_inbox.is_some() {
            return GateIoPlan::Done(Answer::refused("Refused host_owns_ack"));
        }
        GateIoPlan::Ack { through }
    }

    fn commit_ack(&mut self, through: u64, res: Result<()>) -> Result<Answer> {
        if let Err(err) = res {
            return Ok(mouth_error_answer(&err));
        }
        self.state.after_seq = self.state.after_seq.max(through);
        write_state_atomic(&self.state_path, &self.state)?;
        Ok(Answer::ok(format!("Acked {through}")))
    }

    fn poll_inbox(&mut self, conversation_id: Option<String>) -> Result<Answer> {
        let prep = self.prepare_poll_inbox(conversation_id);
        match self.commit_poll_inbox(prep.commit) {
            Ok(()) => Ok(prep.answer),
            Err(err) => Ok(Answer::unavailable(format!("Unavailable: {err:#}"))),
        }
    }

    fn prepare_poll_inbox(&self, conversation_id: Option<String>) -> PollInboxPrep {
        let Some(turn) = self.turn_inbox.as_ref() else {
            return PollInboxPrep { answer: Answer::ok(""), commit: PollInboxCommit::None };
        };
        let normalized_cid = conversation_id.as_deref().filter(|s| !s.is_empty());
        match (turn.conversation_id.as_deref(), normalized_cid) {
            (Some(expected), Some(actual)) if actual == expected => {}
            (Some(_), _) => {
                return PollInboxPrep { answer: Answer::ok(""), commit: PollInboxCommit::None };
            }
            // Before `StreamEvent::Init` establishes the root turn's `conversation_id`, buffer
            // any hook caller carrying a non-empty `conversationId` so a concurrent subagent
            // cannot steal parent `staged_matrix` / `staged_notices` / flush prompts.
            (None, Some(_)) => {
                return PollInboxPrep { answer: Answer::ok(""), commit: PollInboxCommit::None };
            }
            (None, None) => {}
        }
        if turn.flush_injected {
            return PollInboxPrep { answer: Answer::ok(""), commit: PollInboxCommit::None };
        }
        if turn.flush_requested {
            return PollInboxPrep {
                answer: Answer::ok(crate::face_session::MID_TURN_FLUSH_PROMPT),
                commit: PollInboxCommit::Flush,
            };
        }

        let mut already_shown_ids = BTreeSet::new();
        let mut to_inject = Vec::new();
        for d in &turn.staged_matrix {
            if self.client_shown.contains(&d.event_id) {
                already_shown_ids.insert(d.event_id.clone());
            } else {
                to_inject.push(d.clone());
            }
        }
        if to_inject.is_empty() && turn.staged_notices.is_none() {
            let commit = if already_shown_ids.is_empty() {
                PollInboxCommit::None
            } else {
                PollInboxCommit::AlreadyShownOnly { already_shown_ids }
            };
            return PollInboxPrep { answer: Answer::ok(""), commit };
        }

        let (selected_matrix, include_notices, stdout) =
            fit_poll_inbox_payload(&to_inject, turn.staged_notices.as_ref());
        let drain_all_matrix = selected_matrix.len() == to_inject.len();
        let mut selected_matrix_ids: BTreeSet<String> = selected_matrix
            .iter()
            .map(|d| d.event_id.clone())
            .collect();
        // If we are draining the whole matrix queue, also clear already_shown entries.
        // If overflow remains, drain only already_shown entries that sit before the first overflow seq.
        let overflow_min_seq = if drain_all_matrix {
            None
        } else {
            to_inject.get(selected_matrix.len()).map(|d| d.seq)
        };
        for d in &turn.staged_matrix {
            if already_shown_ids.contains(&d.event_id)
                && overflow_min_seq.is_none_or(|floor| d.seq < floor)
            {
                selected_matrix_ids.insert(d.event_id.clone());
            }
        }

        let tail_lines: Vec<TailLine> = if include_notices {
            turn.staged_notices
                .as_ref()
                .map(|n| n.matched_tail.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let next_state = if !selected_matrix.is_empty() || !tail_lines.is_empty() {
            let mut st = self.state.clone();
            if !selected_matrix.is_empty() {
                apply_deliveries(&mut st, &selected_matrix, true);
            }
            if !tail_lines.is_empty() {
                let tail_refs: Vec<&TailLine> = tail_lines.iter().collect();
                apply_tail_lines(&mut st, &tail_refs);
            }
            Some(st)
        } else {
            None
        };

        PollInboxPrep {
            answer: Answer::ok(stdout),
            commit: PollInboxCommit::Deliver {
                selected_matrix_ids,
                include_notices,
                tail_lines,
                next_state,
            },
        }
    }

    fn commit_poll_inbox(&mut self, commit: PollInboxCommit) -> Result<()> {
        match commit {
            PollInboxCommit::None => Ok(()),
            PollInboxCommit::Flush => {
                if let Some(turn) = &mut self.turn_inbox {
                    turn.flush_requested = false;
                    turn.flush_injected = true;
                }
                Ok(())
            }
            PollInboxCommit::AlreadyShownOnly { already_shown_ids } => {
                let rooms: Vec<String> = if let Some(turn) = &mut self.turn_inbox {
                    let mut kept = Vec::new();
                    let mut drained = Vec::new();
                    for d in std::mem::take(&mut turn.staged_matrix) {
                        if already_shown_ids.contains(&d.event_id) {
                            drained.push(d);
                        } else {
                            kept.push(d);
                        }
                    }
                    turn.staged_matrix = kept;
                    let rooms = drained
                        .iter()
                        .flat_map(|d| [d.room_alias.clone(), d.room_id.clone()])
                        .collect();
                    turn.delivered_matrix.extend(drained);
                    rooms
                } else {
                    Vec::new()
                };
                if !rooms.is_empty() {
                    self.prune_gapped_rooms(rooms);
                }
                Ok(())
            }
            PollInboxCommit::Deliver {
                selected_matrix_ids,
                include_notices,
                tail_lines,
                next_state,
            } => {
                if let Some(st) = next_state {
                    write_state_atomic(&self.state_path, &st)?;
                    self.state = st;
                }
                let mut drained_matrix = Vec::new();
                let mut gapped_rooms_to_add = BTreeSet::new();
                if let Some(turn) = &mut self.turn_inbox {
                    let mut remaining = Vec::new();
                    for d in std::mem::take(&mut turn.staged_matrix) {
                        if selected_matrix_ids.contains(&d.event_id) {
                            drained_matrix.push(d);
                        } else {
                            remaining.push(d);
                        }
                    }
                    turn.staged_matrix = remaining;
                    turn.delivered_matrix.extend(drained_matrix.iter().cloned());
                    if include_notices && let Some(notices) = turn.staged_notices.take() {
                        gapped_rooms_to_add = notices.gapped_rooms;
                        turn.delivered_notice_ids.extend(notices.notice_ids);
                    }
                }
                let seen_rooms: Vec<String> = drained_matrix
                    .iter()
                    .flat_map(|d| [d.room_alias.clone(), d.room_id.clone()])
                    .chain(tail_lines.iter().map(|t| t.room.clone()))
                    .collect();
                let pruned = self.prune_gapped_rooms(seen_rooms);
                if !gapped_rooms_to_add.is_empty() {
                    let canonical: BTreeSet<String> = gapped_rooms_to_add
                        .into_iter()
                        .map(|r| self.canonical_room(&r))
                        .filter(|r| !pruned.contains(r))
                        .collect();
                    self.gapped_notice_rooms.extend(canonical);
                }
                Ok(())
            }
        }
    }

    fn prepare_mark_read(&self, room: String, event: String, at_unix_ms: u64) -> GateIoPlan {
        let room = room.trim().to_string();
        let event = event.trim().to_string();
        if room.is_empty() || event.is_empty() {
            return GateIoPlan::Done(Answer::invalid("InvalidInput: --room and --event must not be blank"));
        }
        let read = ChatRead {
            persona: self.config.instance.0.clone(),
            room: room.clone(),
            event_id: event.clone(),
            at_unix_ms,
        };
        GateIoPlan::MarkRead { room, event, read }
    }

    fn prepare_open_direct(&mut self, user: String, text: String, pose: Option<String>, now_ms: u64) -> Result<(GateIoPlan, InFlightReservation)> {
        let user = user.trim().to_string();
        if user.is_empty() || text.trim().is_empty() {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --user and --text must not be blank")), InFlightReservation::default()));
        }
        let normalized_pose = match pose {
            Some(raw) => match normalize_pose(&raw) {
                Some(slug) => Some(slug),
                None => return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --pose must be a lowercase pose slug (e.g. happy, thinking, hood-smug)")), InFlightReservation::default())),
            },
            None => None,
        };
        if let Some(refused) = self.check_daily_cap(now_ms) {
            return Ok((GateIoPlan::Done(refused), InFlightReservation::default()));
        }
        let request_id = format!("od-{now_ms}-{}", self.state.next_send_seq);
        self.state.next_send_seq += 1;
        write_state_atomic(&self.state_path, &self.state)?;

        let request = ChatOpenDirectRequest {
            request_id,
            persona: self.config.instance.0.clone(),
            user_id: user,
            text,
            pose: normalized_pose,
        };
        let reservation = self.reserve_say(utc_day(now_ms), None);
        Ok((GateIoPlan::OpenDirect { request, now_ms }, reservation))
    }

    fn commit_open_direct(&mut self, now_ms: u64, res: Result<ChatOpenDirectReceipt>) -> Result<Answer> {
        let receipt = match res {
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

    fn is_allowed_mod_room(&self, room_key: &str) -> bool {
        self.config.mod_rooms.iter().any(|r| r.eq_ignore_ascii_case(room_key))
    }

    fn is_protected_user(&self, user: &str) -> bool {
        user.eq_ignore_ascii_case(&self.config.own_sender)
            || self.config.protected_users.iter().any(|u| u.eq_ignore_ascii_case(user))
            || self.config.operators.iter().any(|u| u.eq_ignore_ascii_case(user))
            || self.config.minds.iter().any(|u| u.eq_ignore_ascii_case(user))
    }

    fn prepare_redact(&mut self, room: String, event: String, reason: String, now_ms: u64) -> Result<(GateIoPlan, InFlightReservation)> {
        let room = room.trim().to_string();
        let event = event.trim().to_string();
        if room.is_empty() {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --room must not be blank")), InFlightReservation::default()));
        }
        if !event_id_shape(&event) {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --event must be a valid Matrix event id ($...)")), InFlightReservation::default()));
        }
        let reason = match validate_mod_reason(reason) {
            Ok(reason) => reason,
            Err(invalid) => return Ok((GateIoPlan::Done(invalid), InFlightReservation::default())),
        };

        let room_key = self.canonical_room(&room);
        if !self.is_allowed_mod_room(&room_key) {
            return Ok((GateIoPlan::Done(Answer::refused("Refused RoomNotAllowed")), InFlightReservation::default()));
        }
        let known_sender = self.state.rooms.get(&room_key).and_then(|r| {
            r.lines
                .iter()
                .find(|line| line.event_id == event)
                .map(|line| line.sender.as_str())
                .or_else(|| {
                    r.event_authors
                        .iter()
                        .rev()
                        .find(|ea| ea.event_id == event)
                        .map(|ea| ea.sender.as_str())
                })
        });
        match known_sender {
            Some(sender) if self.is_protected_user(sender) => {
                return Ok((GateIoPlan::Done(Answer::refused("Refused ProtectedUser")), InFlightReservation::default()));
            }
            None => {
                return Ok((GateIoPlan::Done(Answer::refused("Refused EventAuthorUnknown")), InFlightReservation::default()));
            }
            Some(_) => {}
        }
        if let Some(refused) = self.check_daily_mod_cap(now_ms) {
            return Ok((GateIoPlan::Done(refused), InFlightReservation::default()));
        }

        let request_id = format!("rd-{now_ms}-{}", self.state.next_send_seq);
        self.state.next_send_seq += 1;
        write_state_atomic(&self.state_path, &self.state)?;

        let request = ChatRedactRequest {
            request_id,
            persona: self.config.instance.0.clone(),
            room: room_key,
            event_id: event,
            reason,
        };
        let reservation = self.reserve_mod(utc_day(now_ms));
        Ok((GateIoPlan::Redact { request, now_ms }, reservation))
    }

    fn commit_redact(&mut self, now_ms: u64, res: Result<ChatRedactReceipt>) -> Result<Answer> {
        let receipt = match res {
            Ok(receipt) => receipt,
            Err(err) => return Ok(mouth_error_answer(&err)),
        };
        match receipt.outcome {
            RedactOutcome::Redacted => {
                self.increment_daily_mod_actions(now_ms);
                write_state_atomic(&self.state_path, &self.state)?;
                Ok(Answer::ok(format!(
                    "Redacted room={} event={} audit={}",
                    receipt.room_id.as_deref().unwrap_or("-"),
                    receipt.event_id.as_deref().unwrap_or("-"),
                    receipt.audit_event_id.as_deref().unwrap_or("-"),
                )))
            }
            RedactOutcome::AlreadyRedacted => Ok(Answer::ok(format!(
                "AlreadyRedacted room={} event={}",
                receipt.room_id.as_deref().unwrap_or("-"),
                receipt.event_id.as_deref().unwrap_or("-"),
            ))),
            RedactOutcome::RedactFailed => Ok(Answer::unavailable("Unavailable: RedactFailed")),
            other => Ok(Answer::refused(format!("Refused {}", other.name()))),
        }
    }

    fn prepare_kick(&mut self, room: String, user: String, reason: String, now_ms: u64) -> Result<(GateIoPlan, InFlightReservation)> {
        let room = room.trim().to_string();
        let user = user.trim().to_string();
        if room.is_empty() {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --room must not be blank")), InFlightReservation::default()));
        }
        if !matrix_user_id(&user) {
            return Ok((GateIoPlan::Done(Answer::invalid("InvalidInput: --user must be a valid Matrix user id (@localpart:server)")), InFlightReservation::default()));
        }
        let reason = match validate_mod_reason(reason) {
            Ok(reason) => reason,
            Err(invalid) => return Ok((GateIoPlan::Done(invalid), InFlightReservation::default())),
        };

        let room_key = self.canonical_room(&room);
        if !self.is_allowed_mod_room(&room_key) {
            return Ok((GateIoPlan::Done(Answer::refused("Refused RoomNotAllowed")), InFlightReservation::default()));
        }
        if self.is_protected_user(&user) {
            return Ok((GateIoPlan::Done(Answer::refused("Refused ProtectedUser")), InFlightReservation::default()));
        }
        if let Some(refused) = self.check_daily_mod_cap(now_ms) {
            return Ok((GateIoPlan::Done(refused), InFlightReservation::default()));
        }

        let request_id = format!("kk-{now_ms}-{}", self.state.next_send_seq);
        self.state.next_send_seq += 1;
        write_state_atomic(&self.state_path, &self.state)?;

        let request = ChatKickRequest {
            request_id,
            persona: self.config.instance.0.clone(),
            room: room_key,
            user_id: user.clone(),
            reason,
        };
        let reservation = self.reserve_mod(utc_day(now_ms));
        Ok((GateIoPlan::Kick { user, request, now_ms }, reservation))
    }

    fn commit_kick(&mut self, user: &str, now_ms: u64, res: Result<ChatKickReceipt>) -> Result<Answer> {
        let receipt = match res {
            Ok(receipt) => receipt,
            Err(err) => return Ok(mouth_error_answer(&err)),
        };
        match receipt.outcome {
            KickOutcome::Kicked => {
                self.increment_daily_mod_actions(now_ms);
                write_state_atomic(&self.state_path, &self.state)?;
                Ok(Answer::ok(format!(
                    "Kicked room={} user={} audit={}",
                    receipt.room_id.as_deref().unwrap_or("-"),
                    user,
                    receipt.audit_event_id.as_deref().unwrap_or("-"),
                )))
            }
            KickOutcome::KickFailed => Ok(Answer::unavailable("Unavailable: KickFailed")),
            other => Ok(Answer::refused(format!("Refused {}", other.name()))),
        }
    }

    fn check_daily_cap(&self, now_ms: u64) -> Option<Answer> {
        let cap = self.config.daily_cap?;
        let today = utc_day(now_ms);
        let committed = if self.state.daily_says.utc_day == today { self.state.daily_says.count } else { 0 };
        let in_flight = self.in_flight_says.get(&today).copied().unwrap_or(0);
        let used = committed.saturating_add(in_flight);
        (used >= cap).then(|| Answer::refused(format!("Refused daily_cap: {used}/{cap} outbound sends on {today}")))
    }

    fn increment_daily_says(&mut self, now_ms: u64) {
        let today = utc_day(now_ms);
        match today.as_str().cmp(self.state.daily_says.utc_day.as_str()) {
            std::cmp::Ordering::Equal => {
                self.state.daily_says.count = self.state.daily_says.count.saturating_add(1);
            }
            std::cmp::Ordering::Greater => {
                self.state.daily_says = DailySays { utc_day: today, count: 1 };
            }
            // Out-of-order commit from an earlier UTC day across midnight must never rewind today's count.
            std::cmp::Ordering::Less => {}
        }
    }

    fn check_daily_mod_cap(&self, now_ms: u64) -> Option<Answer> {
        let cap = self.config.daily_mod_cap?;
        let today = utc_day(now_ms);
        let committed = if self.state.daily_mod_actions.utc_day == today {
            self.state.daily_mod_actions.count
        } else {
            0
        };
        let in_flight = self.in_flight_mod_actions.get(&today).copied().unwrap_or(0);
        let used = committed.saturating_add(in_flight);
        (used >= cap).then(|| Answer::refused("Refused DailyLimit"))
    }

    fn increment_daily_mod_actions(&mut self, now_ms: u64) {
        let today = utc_day(now_ms);
        match today.as_str().cmp(self.state.daily_mod_actions.utc_day.as_str()) {
            std::cmp::Ordering::Equal => {
                self.state.daily_mod_actions.count =
                    self.state.daily_mod_actions.count.saturating_add(1);
            }
            std::cmp::Ordering::Greater => {
                self.state.daily_mod_actions = DailySays { utc_day: today, count: 1 };
            }
            std::cmp::Ordering::Less => {}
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
        if self.config.daily_mod_cap.is_some() || !self.config.mod_rooms.is_empty() {
            let mod_used = if self.state.daily_mod_actions.utc_day == today {
                self.state.daily_mod_actions.count
            } else {
                0
            };
            let mod_cap = self
                .config
                .daily_mod_cap
                .map_or_else(|| "none".to_string(), |c| c.to_string());
            out.push_str(&format!("daily_mod_actions {mod_used}/{mod_cap}\n"));
        }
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

enum GateIoPlan {
    Done(Answer),
    Pending {
        ack: bool,
        after_seq: u64,
        instance: String,
    },
    Tail {
        room_filter: Option<String>,
        after_seq: u64,
    },
    Say {
        room_key: String,
        is_resend: bool,
        request: ChatSendRequest,
        now_ms: u64,
    },
    Ack {
        through: u64,
    },
    MarkRead {
        room: String,
        event: String,
        read: ChatRead,
    },
    OpenDirect {
        request: ChatOpenDirectRequest,
        now_ms: u64,
    },
    Redact {
        request: ChatRedactRequest,
        now_ms: u64,
    },
    Kick {
        user: String,
        request: ChatKickRequest,
        now_ms: u64,
    },
}

enum GateIoResult {
    Done(Answer),
    Pending {
        pending: Result<ChatPending>,
        acked_seq: Option<u64>,
        ack_err: Option<anyhow::Error>,
    },
    Tail {
        room_filter: Option<String>,
        pending: Result<ChatPending>,
    },
    Say {
        room_key: String,
        req_id: String,
        is_resend: bool,
        now_ms: u64,
        res: Result<ChatSendReceipt>,
    },
    Ack {
        through: u64,
        res: Result<()>,
    },
    MarkRead {
        room: String,
        event: String,
        res: Result<()>,
    },
    OpenDirect {
        now_ms: u64,
        res: Result<ChatOpenDirectReceipt>,
    },
    Redact {
        now_ms: u64,
        res: Result<ChatRedactReceipt>,
    },
    Kick {
        user: String,
        now_ms: u64,
        res: Result<ChatKickReceipt>,
    },
}

fn execute_gate_io<C: Chat>(chat: &Mutex<C>, plan: GateIoPlan) -> Result<GateIoResult> {
    match plan {
        GateIoPlan::Done(answer) => Ok(GateIoResult::Done(answer)),
        GateIoPlan::Pending { ack, after_seq, instance } => {
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let pending = guard.pending(after_seq);
            let mut acked_seq = None;
            let mut ack_err = None;
            if ack
                && let Ok(ref p) = pending
                && p.persona == instance
            {
                let max_seq = p.deliveries.iter().fold(after_seq, |acc, d| acc.max(d.seq));
                if max_seq > after_seq {
                    match guard.ack(max_seq) {
                        Ok(()) => acked_seq = Some(max_seq),
                        Err(err) => ack_err = Some(err),
                    }
                }
            }
            Ok(GateIoResult::Pending { pending, acked_seq, ack_err })
        }
        GateIoPlan::Tail { room_filter, after_seq } => {
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let pending = guard.pending(after_seq);
            Ok(GateIoResult::Tail { room_filter, pending })
        }
        GateIoPlan::Say { room_key, is_resend, request, now_ms } => {
            let req_id = request.request_id.clone();
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let res = guard.send(&request);
            Ok(GateIoResult::Say { room_key, req_id, is_resend, now_ms, res })
        }
        GateIoPlan::Ack { through } => {
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let res = guard.ack(through);
            Ok(GateIoResult::Ack { through, res })
        }
        GateIoPlan::MarkRead { room, event, read } => {
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let res = guard.read(&read);
            Ok(GateIoResult::MarkRead { room, event, res })
        }
        GateIoPlan::OpenDirect { request, now_ms } => {
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let res = guard.open_direct(&request);
            Ok(GateIoResult::OpenDirect { now_ms, res })
        }
        GateIoPlan::Redact { request, now_ms } => {
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let res = guard.redact(&request);
            Ok(GateIoResult::Redact { now_ms, res })
        }
        GateIoPlan::Kick { user, request, now_ms } => {
            let guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
            let res = guard.kick(&request);
            Ok(GateIoResult::Kick { user, now_ms, res })
        }
    }
}

fn fetch_pending_pages<C: Chat>(
    chat: &C,
    initial_after_seq: u64,
    expected_persona: &str,
) -> Result<ChatPending> {
    let mut all = chat.pending(initial_after_seq)?;
    if all.persona != expected_persona {
        bail!(
            "Refused PersonaMismatch: mouth answered for {}, expected {}",
            all.persona,
            expected_persona
        );
    }
    let mut after = all
        .deliveries
        .iter()
        .map(|delivery| delivery.seq)
        .max()
        .unwrap_or(initial_after_seq);
    if after <= initial_after_seq {
        return Ok(all);
    }
    for _ in 1..FETCH_PENDING_MAX_PAGES {
        let mut page = chat.pending(after)?;
        if page.persona != expected_persona {
            bail!(
                "Refused PersonaMismatch: mouth answered for {}, expected {}",
                page.persona,
                expected_persona
            );
        }
        let Some(top) = page.deliveries.iter().map(|delivery| delivery.seq).max() else {
            break;
        };
        if top <= after {
            break;
        }
        after = top;
        all.deliveries.append(&mut page.deliveries);
    }
    Ok(all)
}

/// Executes a paginated `fetch_pending` without holding the `Engine` mutex across blocking RUDP I/O.
pub(crate) fn fetch_pending_shared<C: Chat>(engine: &Arc<Mutex<Engine<C>>>) -> Result<ChatPending> {
    let (chat, after_seq, instance) = {
        let guard = engine
            .lock()
            .map_err(|_| anyhow!("chat gate engine lock poisoned"))?;
        (
            Arc::clone(&guard.chat_link),
            guard.state.after_seq,
            guard.config.instance.0.clone(),
        )
    };
    let chat_guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
    fetch_pending_pages(&*chat_guard, after_seq, &instance)
}

/// Advances and persists the mouth ack cursor without holding the `Engine` mutex across blocking RUDP I/O.
pub(crate) fn ack_through_shared<C: Chat>(engine: &Arc<Mutex<Engine<C>>>, through: u64) -> Result<()> {
    let chat = {
        let guard = engine
            .lock()
            .map_err(|_| anyhow!("chat gate engine lock poisoned"))?;
        if through <= guard.state.after_seq {
            return Ok(());
        }
        Arc::clone(&guard.chat_link)
    };
    {
        let chat_guard = chat.lock().map_err(|_| anyhow!("chat link lock poisoned"))?;
        chat_guard.ack(through)?;
    }
    let mut guard = engine
        .lock()
        .map_err(|_| anyhow!("chat gate engine lock poisoned"))?;
    if through > guard.state.after_seq {
        guard.state.after_seq = through;
        write_state_atomic(&guard.state_path, &guard.state)?;
    }
    Ok(())
}

#[derive(Default)]
struct InFlightReservation {
    say_day: Option<String>,
    mod_day: Option<String>,
    req_id: Option<String>,
}

struct ReservationGuard<'a, C: Chat> {
    engine: &'a Arc<Mutex<Engine<C>>>,
    reservation: Option<InFlightReservation>,
}

impl<C: Chat> Drop for ReservationGuard<'_, C> {
    fn drop(&mut self) {
        if let Some(reservation) = self.reservation.take()
            && let Ok(mut guard) = self.engine.lock()
        {
            guard.release_reservation(reservation);
        }
    }
}

/// Executes one gate request over a shared `Arc<Mutex<Engine<C>>>`, dropping the
/// `Engine` mutex across any blocking `Chat` (RUDP) I/O while holding any
/// reserved daily-cap slot or in-flight `pending_send` request id until commit
/// or drop.
pub(crate) fn handle_shared<C: Chat>(
    engine: &Arc<Mutex<Engine<C>>>,
    request: Request,
    now_ms: u64,
) -> Result<Answer> {
    let (plan, reservation, chat) = {
        let mut guard = engine
            .lock()
            .map_err(|_| anyhow!("chat gate engine lock poisoned"))?;
        let (plan, reservation) = guard.prepare_request(request, now_ms)?;
        if let GateIoPlan::Done(answer) = plan {
            guard.release_reservation(reservation);
            return Ok(answer);
        }
        (plan, reservation, Arc::clone(&guard.chat_link))
    };
    let mut res_guard = ReservationGuard { engine, reservation: Some(reservation) };
    let io_res = execute_gate_io(&chat, plan)?;
    let mut guard = engine
        .lock()
        .map_err(|_| anyhow!("chat gate engine lock poisoned"))?;
    let answer = guard.commit_io_result(io_res);
    if let Some(reservation) = res_guard.reservation.take() {
        guard.release_reservation(reservation);
    }
    answer
}

/// Bound `0600` Unix gate socket ready to accept client requests.
/// Best-effort unlinks its socket path on clean drop.
pub(crate) struct GateListener {
    inner: socket::InnerListener,
    path: PathBuf,
}

impl Drop for GateListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Binds the `0600` Unix gate socket without starting the accept loop.
pub(crate) fn bind_gate(socket: &Path) -> Result<GateListener> {
    let inner = socket::bind(socket)?;
    Ok(GateListener { inner, path: socket.to_path_buf() })
}

/// Runs the non-blocking accept loop over a shared `Arc<Mutex<Engine<C>>>` until `stop` is raised.
/// Accepted connections are handled concurrently so `PollInbox` never starves behind slow RUDP calls.
pub(crate) fn serve_bound<C: Chat + Send>(
    listener: GateListener,
    engine: &Arc<Mutex<Engine<C>>>,
    stop: &AtomicBool,
    now_ms: impl Fn() -> u64 + Sync,
) -> Result<()> {
    let res = socket::serve_bound(&listener.inner, engine, stop, &now_ms);
    drop(listener);
    res
}

/// Runs the host gate on a `0600` Unix socket until stopped or an I/O error occurs.
pub fn serve_gate(config: Config, chat: impl Chat, socket: &Path, now_ms: impl Fn() -> u64) -> Result<()> {
    let _instance_lock = acquire_instance_lock(&config.state_dir)?;
    let engine = Arc::new(Mutex::new(Engine::open(config, chat, now_ms())?));
    let listener = bind_gate(socket)?;
    let stop = AtomicBool::new(false);
    let res = socket::serve_bound_inline(&listener.inner, &engine, &stop, &now_ms);
    drop(listener);
    res
}

/// Sends one `Request` to a running `mind-chat gate` Unix socket.
pub fn call_socket(socket: &Path, request: &Request) -> Result<Answer> {
    socket::call(socket, request)
}

#[cfg(unix)]
mod socket {
    use std::fs::{self, DirBuilder, Permissions};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyhow::{Context, Result};

    #[cfg(test)]
    use super::Config;
    use super::{Answer, Engine, MAX_LINE_BYTES, Request, handle_shared};
    use crate::chat_client::Chat;

    const IO_TIMEOUT: Duration = Duration::from_secs(30);
    const ACCEPT_POLL: Duration = Duration::from_millis(25);
    const MAX_CONCURRENT_CONNS: usize = 16;
    static BIND_SEQ: AtomicU64 = AtomicU64::new(0);

    pub(super) struct InnerListener(UnixListener);

    struct ConnSlot<'a>(&'a AtomicUsize);

    impl Drop for ConnSlot<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn bind_restricted(socket: &Path) -> Result<UnixListener> {
        let parent = socket.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
        let seq = BIND_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_path = parent.join(format!(".cg-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&stage_path);
        let mut dir_builder = DirBuilder::new();
        dir_builder.mode(0o700);
        dir_builder
            .create(&stage_path)
            .with_context(|| format!("failed to create staging dir {}", stage_path.display()))?;
        let outcome = (|| {
            fs::set_permissions(&stage_path, Permissions::from_mode(0o700))
                .with_context(|| format!("failed to chmod 0700 {}", stage_path.display()))?;
            let staged_sock = stage_path.join("s");
            let listener = UnixListener::bind(&staged_sock)
                .with_context(|| format!("failed to bind chat gate socket {}", socket.display()))?;
            fs::set_permissions(&staged_sock, Permissions::from_mode(0o600))
                .with_context(|| format!("failed to chmod 0600 {}", staged_sock.display()))?;
            fs::rename(&staged_sock, socket)
                .with_context(|| format!("failed to install chat gate socket {}", socket.display()))?;
            Ok(listener)
        })();
        let _ = fs::remove_dir_all(&stage_path);
        outcome
    }

    pub(super) fn bind(socket: &Path) -> Result<InnerListener> {
        let listener = bind_restricted(socket)?;
        listener
            .set_nonblocking(true)
            .with_context(|| format!("failed to set non-blocking mode on {}", socket.display()))?;
        Ok(InnerListener(listener))
    }

    fn handle_connection<C: Chat>(
        mut stream: UnixStream,
        engine: &Arc<Mutex<Engine<C>>>,
        expected_uid: u32,
        now_ms: &(dyn Fn() -> u64 + Sync),
    ) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        match read_request(&stream, expected_uid) {
            Ok(Request::PollInbox { conversation_id }) => match engine.lock() {
                Ok(mut guard) => {
                    let prep = guard.prepare_poll_inbox(conversation_id);
                    if let Ok(encoded) = serde_json::to_string(&prep.answer) {
                        if writeln!(stream, "{encoded}")
                            .and_then(|()| stream.flush())
                            .is_ok()
                        {
                            if let Err(err) = guard.commit_poll_inbox(prep.commit) {
                                eprintln!("mind-chat gate: poll_inbox commit failed: {err:#}");
                            }
                        } else {
                            drop(prep.commit);
                        }
                    } else {
                        drop(prep.commit);
                    }
                }
                Err(_) => {
                    if let Ok(encoded) = serde_json::to_string(&Answer::unavailable(
                        "Unavailable: chat gate engine lock poisoned",
                    )) {
                        let _ = writeln!(stream, "{encoded}").and_then(|()| stream.flush());
                    }
                }
            },
            Ok(request) => {
                let answer = match handle_shared(engine, request, now_ms()) {
                    Ok(answer) => answer,
                    Err(err) => Answer::unavailable(format!("Unavailable: {err:#}")),
                };
                if let Ok(encoded) = serde_json::to_string(&answer) {
                    let _ = writeln!(stream, "{encoded}").and_then(|()| stream.flush());
                }
            }
            Err(answer) => {
                if let Ok(encoded) = serde_json::to_string(&answer) {
                    let _ = writeln!(stream, "{encoded}").and_then(|()| stream.flush());
                }
            }
        }
    }

    pub(super) fn serve_bound<C: Chat + Send>(
        listener: &InnerListener,
        engine: &Arc<Mutex<Engine<C>>>,
        stop: &AtomicBool,
        now_ms: &(dyn Fn() -> u64 + Sync),
    ) -> Result<()> {
        let expected_uid = rustix::process::geteuid().as_raw();
        let active = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            while !stop.load(Ordering::Acquire) {
                match listener.0.accept() {
                    Ok((stream, _)) => {
                        let prev = active.fetch_add(1, Ordering::AcqRel);
                        if prev < MAX_CONCURRENT_CONNS {
                            let slot = ConnSlot(&active);
                            scope.spawn(move || {
                                let _slot = slot;
                                handle_connection(stream, engine, expected_uid, now_ms);
                            });
                        } else {
                            active.fetch_sub(1, Ordering::AcqRel);
                            handle_connection(stream, engine, expected_uid, now_ms);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(ACCEPT_POLL);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(err) => return Err(err).context("accept failed on chat gate socket"),
                }
            }
            Ok(())
        })
    }

    pub(super) fn serve_bound_inline<C: Chat>(
        listener: &InnerListener,
        engine: &Arc<Mutex<Engine<C>>>,
        stop: &AtomicBool,
        now_ms: &dyn Fn() -> u64,
    ) -> Result<()> {
        let expected_uid = rustix::process::geteuid().as_raw();
        serve_bound_with_uid(listener, engine, expected_uid, stop, now_ms, None)
    }

    #[cfg(test)]
    pub(super) fn serve(
        config: Config,
        chat: impl Chat,
        socket: &Path,
        now_ms: impl Fn() -> u64,
        max_requests: Option<usize>,
    ) -> Result<()> {
        let expected_uid = rustix::process::geteuid().as_raw();
        let engine = Arc::new(Mutex::new(Engine::open(config, chat, now_ms())?));
        let listener = super::bind_gate(socket)?;
        let stop = AtomicBool::new(false);
        let res = serve_bound_with_uid(&listener.inner, &engine, expected_uid, &stop, &now_ms, max_requests);
        drop(listener);
        res
    }

    fn serve_bound_with_uid<C: Chat>(
        listener: &InnerListener,
        engine: &Arc<Mutex<Engine<C>>>,
        expected_uid: u32,
        stop: &AtomicBool,
        now_ms: &dyn Fn() -> u64,
        max_requests: Option<usize>,
    ) -> Result<()> {
        let mut served = 0usize;
        while !stop.load(Ordering::Acquire) {
            match listener.0.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                    match read_request(&stream, expected_uid) {
                        Ok(Request::PollInbox { conversation_id }) => match engine.lock() {
                            Ok(mut guard) => {
                                let prep = guard.prepare_poll_inbox(conversation_id);
                                let encoded = serde_json::to_string(&prep.answer)?;
                                if writeln!(stream, "{encoded}")
                                    .and_then(|()| stream.flush())
                                    .is_ok()
                                {
                                    if let Err(err) = guard.commit_poll_inbox(prep.commit) {
                                        eprintln!("mind-chat gate: poll_inbox commit failed: {err:#}");
                                    }
                                } else {
                                    drop(prep.commit);
                                }
                            }
                            Err(_) => {
                                let encoded = serde_json::to_string(&Answer::unavailable(
                                    "Unavailable: chat gate engine lock poisoned",
                                ))?;
                                let _ = writeln!(stream, "{encoded}").and_then(|()| stream.flush());
                            }
                        },
                        Ok(request) => {
                            let answer = match handle_shared(engine, request, now_ms()) {
                                Ok(answer) => answer,
                                Err(err) => Answer::unavailable(format!("Unavailable: {err:#}")),
                            };
                            let encoded = serde_json::to_string(&answer)?;
                            let _ = writeln!(stream, "{encoded}").and_then(|()| stream.flush());
                        }
                        Err(answer) => {
                            let encoded = serde_json::to_string(&answer)?;
                            let _ = writeln!(stream, "{encoded}").and_then(|()| stream.flush());
                        }
                    }
                    served += 1;
                    if max_requests.is_some_and(|max| served >= max) {
                        break;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(ACCEPT_POLL);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err).context("accept failed on chat gate socket"),
            }
        }
        Ok(())
    }

    fn check_peer_uid(stream: &UnixStream, expected_uid: u32) -> std::result::Result<(), Answer> {
        let creds = rustix::net::sockopt::socket_peercred(stream)
            .map_err(|err| Answer::refused(format!("Refused PeerCred: {err}")))?;
        let peer_uid = creds.uid.as_raw();
        if peer_uid != expected_uid {
            return Err(Answer::refused(format!(
                "Refused PeerUid: peer uid {peer_uid} != expected {expected_uid}"
            )));
        }
        Ok(())
    }

    fn read_request(stream: &UnixStream, expected_uid: u32) -> std::result::Result<Request, Answer> {
        check_peer_uid(stream, expected_uid)?;
        let mut reader = BufReader::new(stream.take(MAX_LINE_BYTES));
        let mut line = String::new();
        if let Err(err) = reader.read_line(&mut line) {
            return Err(Answer::unavailable(format!("Unavailable: socket read failed: {err}")));
        }
        serde_json::from_str(&line).map_err(|err| Answer::invalid(format!("InvalidInput: malformed gate request: {err}")))
    }

    #[cfg(test)]
    pub(super) fn handle_stream<C: Chat>(
        engine: &mut Engine<C>,
        stream: &UnixStream,
        expected_uid: u32,
        now_ms: &dyn Fn() -> u64,
    ) -> Answer {
        match read_request(stream, expected_uid) {
            Ok(Request::PollInbox { conversation_id }) => {
                let prep = engine.prepare_poll_inbox(conversation_id);
                let answer = prep.answer;
                let _ = engine.commit_poll_inbox(prep.commit);
                answer
            }
            Ok(request) => match engine.handle(request, now_ms()) {
                Ok(answer) => answer,
                Err(err) => Answer::unavailable(format!("Unavailable: {err:#}")),
            },
            Err(answer) => answer,
        }
    }

    #[cfg(test)]
    pub(super) fn write_and_commit_poll_inbox<C: Chat>(
        engine: &mut Engine<C>,
        stream: &mut UnixStream,
        conversation_id: Option<String>,
    ) -> bool {
        let prep = engine.prepare_poll_inbox(conversation_id);
        let Ok(encoded) = serde_json::to_string(&prep.answer) else {
            return false;
        };
        if writeln!(stream, "{encoded}").and_then(|()| stream.flush()).is_ok() {
            let _ = engine.commit_poll_inbox(prep.commit);
            true
        } else {
            drop(prep.commit);
            false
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
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use anyhow::{Result, bail};

    use super::{Answer, Engine, Request};
    use crate::chat_client::Chat;

    pub(super) struct InnerListener;

    pub(super) fn bind(_socket: &Path) -> Result<InnerListener> {
        bail!("mind-chat Unix socket gate is only supported on Unix")
    }

    pub(super) fn serve_bound<C: Chat + Send>(
        _listener: &InnerListener,
        _engine: &Arc<Mutex<Engine<C>>>,
        _stop: &AtomicBool,
        _now_ms: &(dyn Fn() -> u64 + Sync),
    ) -> Result<()> {
        bail!("mind-chat Unix socket gate is only supported on Unix")
    }

    pub(super) fn serve_bound_inline<C: Chat>(
        _listener: &InnerListener,
        _engine: &Arc<Mutex<Engine<C>>>,
        _stop: &AtomicBool,
        _now_ms: &dyn Fn() -> u64,
    ) -> Result<()> {
        bail!("mind-chat Unix socket gate is only supported on Unix")
    }

    pub(super) fn call(_socket: &Path, _request: &Request) -> Result<Answer> {
        bail!("mind-chat Unix socket gate is only supported on Unix")
    }
}

enum PollInboxCommit {
    None,
    Flush,
    AlreadyShownOnly {
        already_shown_ids: BTreeSet<String>,
    },
    Deliver {
        selected_matrix_ids: BTreeSet<String>,
        include_notices: bool,
        tail_lines: Vec<TailLine>,
        next_state: Option<GateState>,
    },
}

struct PollInboxPrep {
    answer: Answer,
    commit: PollInboxCommit,
}

fn encoded_answer_fits(stdout: &str) -> bool {
    // +1 for the trailing '\n' written by writeln! on the gate socket.
    serde_json::to_string(&Answer::ok(stdout))
        .is_ok_and(|json| json.len().saturating_add(1) <= MAX_POLL_INBOX_LINE_BYTES)
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn truncate_text_for_json_limit(text: &str, suffix: &str, build_stdout: impl Fn(&str) -> String) -> String {
    let mut low = 0usize;
    let mut high = text.len();
    let mut best = String::new();
    while low <= high {
        let mid = low + (high - low) / 2;
        let prefix = truncate_utf8_prefix(text, mid);
        let candidate_body = format!("{prefix}{suffix}");
        let candidate_stdout = build_stdout(&candidate_body);
        if encoded_answer_fits(&candidate_stdout) {
            best = candidate_stdout;
            if mid == text.len() {
                break;
            }
            low = mid.saturating_add(1);
        } else if mid == 0 {
            break;
        } else {
            high = mid - 1;
        }
    }
    best
}

fn fit_poll_inbox_payload(
    to_inject: &[ChatDelivery],
    staged_notices: Option<&StagedNotices>,
) -> (Vec<ChatDelivery>, bool, String) {
    let mut selected = Vec::new();
    for delivery in to_inject {
        let mut candidate = selected.clone();
        candidate.push(delivery.clone());
        let refs: Vec<&ChatDelivery> = candidate.iter().collect();
        let formatted = crate::face_session::format_waking_batch(&refs);
        if encoded_answer_fits(&formatted) {
            selected = candidate;
        } else {
            break;
        }
    }

    // If even the first matrix delivery exceeds the socket line cap, truncate its text
    // (and metadata if needed) with an explicit marker so the queue cannot wedge or drop silently.
    if selected.is_empty() && !to_inject.is_empty() {
        let first = to_inject[0].clone();
        let suffix = "\n[truncated by gate size limit]";
        let formatted = truncate_text_for_json_limit(&first.text, suffix, |body| {
            let mut single = first.clone();
            single.text = body.to_string();
            let refs = [&single];
            crate::face_session::format_waking_batch(&refs)
        });
        if !formatted.is_empty() {
            return (vec![first], false, formatted);
        }
        // Non-body metadata alone exceeded MAX_POLL_INBOX_LINE_BYTES: strip large optional fields
        // and retry before falling back to a compact placeholder line.
        let mut stripped = first.clone();
        stripped.context.clear();
        stripped.reply_to = crate::chat_client::ReplyLink::Absent;
        stripped.image = None;
        if stripped.sender_display.len() > 128 {
            stripped.sender_display = truncate_utf8_prefix(&stripped.sender_display, 128).to_string();
        }
        let formatted = truncate_text_for_json_limit(&stripped.text, suffix, |body| {
            let mut single = stripped.clone();
            single.text = body.to_string();
            let refs = [&single];
            crate::face_session::format_waking_batch(&refs)
        });
        if !formatted.is_empty() {
            return (vec![first], false, formatted);
        }
        let placeholder = format!(
            "Incoming Matrix messages (oldest first):\n\n--- [delivery seq={} metadata truncated by gate size limit]\n",
            first.seq
        );
        return (vec![first], false, placeholder);
    }

    let drain_all_matrix = selected.len() == to_inject.len();
    let matrix_stdout = if selected.is_empty() {
        None
    } else {
        let refs: Vec<&ChatDelivery> = selected.iter().collect();
        Some(crate::face_session::format_waking_batch(&refs))
    };

    if drain_all_matrix && let Some(notices) = staged_notices {
        let notice_text = notices.batch_text.as_str();
        if notice_text.is_empty() {
            return (selected, true, matrix_stdout.unwrap_or_default());
        }
        let combined = match &matrix_stdout {
            Some(m) => format!("{m}\n\n{notice_text}"),
            None => notice_text.to_string(),
        };
        if encoded_answer_fits(&combined) {
            return (selected, true, combined);
        }
        if matrix_stdout.is_some() {
            // Keep notices staged for the next poll without overflowing this response.
            return (selected, false, matrix_stdout.unwrap_or_default());
        }
        // Single notice batch alone exceeds the socket line cap: truncate cleanly so it cannot wedge.
        let end_marker = "\n<<<SELF_TO_FACE_NOTICES_END>>>\n";
        let (body, suffix) = if let Some(stripped) = notice_text.strip_suffix(end_marker) {
            (stripped, "\n[truncated by gate size limit]\n<<<SELF_TO_FACE_NOTICES_END>>>\n")
        } else {
            (notice_text, "\n[truncated by gate size limit]")
        };
        let truncated = truncate_text_for_json_limit(body, suffix, str::to_string);
        let out = if truncated.is_empty() {
            "<<<SELF_TO_FACE_NOTICES_BEGIN>>>\n[truncated by gate size limit]\n<<<SELF_TO_FACE_NOTICES_END>>>\n".to_string()
        } else {
            truncated
        };
        return (selected, true, out);
    }

    (selected, false, matrix_stdout.unwrap_or_default())
}

fn validate_mod_reason(reason: String) -> std::result::Result<String, Answer> {
    let trimmed = reason.trim().to_string();
    if trimmed.is_empty() {
        return Err(Answer::invalid("InvalidInput: --reason must not be blank"));
    }
    if trimmed.len() > MAX_MOD_REASON_BYTES {
        return Err(Answer::invalid(format!(
            "InvalidInput: --reason must be at most {MAX_MOD_REASON_BYTES} bytes"
        )));
    }
    Ok(trimmed)
}

fn mouth_error_answer(err: &anyhow::Error) -> Answer {
    if let Some(MouthRefused(refusal)) = err.downcast_ref::<MouthRefused>() {
        Answer::refused(format!("Refused {}", refusal.name()))
    } else {
        Answer::unavailable(format!("Unavailable: {err:#}"))
    }
}

fn canonical_room_in(state: &GateState, room: &str) -> String {
    state.aliases.get(room).cloned().unwrap_or_else(|| room.to_string())
}

fn apply_deliveries(state: &mut GateState, deliveries: &[ChatDelivery], shown: bool) -> Vec<String> {
    let mut advanced_rooms = Vec::new();
    for delivery in deliveries {
        if delivery.room_id != delivery.room_alias {
            state.aliases.insert(delivery.room_id.clone(), delivery.room_alias.clone());
        }
        let room = state.rooms.entry(delivery.room_alias.clone()).or_default();
        for ctx in &delivery.context {
            record_line(
                room,
                RecordedLine {
                    event_id: format!("ctx:{}:{}", ctx.at_unix_ms, ctx.sender),
                    sender: ctx.sender.clone(),
                    at_unix_ms: ctx.at_unix_ms,
                    local_send: false,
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
                local_send: false,
            },
            false,
        );
        if shown && advance_seen(room, &delivery.event_id, delivery.at_unix_ms) {
            advanced_rooms.push(delivery.room_alias.clone());
            advanced_rooms.push(delivery.room_id.clone());
        }
    }
    advanced_rooms
}

fn apply_tail_lines(state: &mut GateState, lines: &[&TailLine]) -> Vec<String> {
    let mut advanced_rooms = Vec::new();
    for entry in lines {
        let room_key = canonical_room_in(state, &entry.room);
        let room = state.rooms.entry(room_key.clone()).or_default();
        record_line(
            room,
            RecordedLine {
                event_id: entry.event_id.clone(),
                sender: entry.sender.clone(),
                at_unix_ms: entry.at_unix_ms,
                local_send: false,
            },
            false,
        );
        if advance_seen(room, &entry.event_id, entry.at_unix_ms) {
            advanced_rooms.push(entry.room.clone());
            advanced_rooms.push(room_key);
        }
    }
    advanced_rooms
}

fn advance_seen(room: &mut RoomState, event_id: &str, at_unix_ms: u64) -> bool {
    if room.seen_event_id.is_none() || at_unix_ms >= room.seen_at_unix_ms {
        let changed = room.seen_event_id.as_deref() != Some(event_id)
            || at_unix_ms > room.seen_at_unix_ms;
        room.seen_event_id = Some(event_id.to_string());
        room.seen_at_unix_ms = at_unix_ms;
        changed
    } else {
        false
    }
}

pub(crate) fn is_minds_coordination_room(room_key: &str) -> bool {
    room_key
        .strip_prefix('#')
        .map(|rest| rest.split_once(':').map_or(rest, |(local, _)| local))
        .is_some_and(|local| local.eq_ignore_ascii_case("minds"))
}

fn record_line(room: &mut RoomState, line: RecordedLine, is_context: bool) {
    if is_context {
        if let Some(held) = room
            .lines
            .iter_mut()
            .find(|held| held.at_unix_ms == line.at_unix_ms && held.sender == line.sender)
        {
            held.local_send = false;
            return;
        }
        if let Some((best_idx, _)) = room
            .lines
            .iter()
            .enumerate()
            .filter(|(_, held)| {
                held.local_send
                    && held.sender == line.sender
                    && held.at_unix_ms.abs_diff(line.at_unix_ms) <= CONTEXT_DEDUPE_SKEW_MS
            })
            .min_by_key(|(_, held)| held.at_unix_ms.abs_diff(line.at_unix_ms))
        {
            room.lines[best_idx].at_unix_ms = line.at_unix_ms;
            room.lines[best_idx].local_send = false;
            room.lines.sort_by_key(|held| held.at_unix_ms);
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
    if !is_context && !line.event_id.starts_with("ctx:") {
        record_event_author(room, &line.event_id, &line.sender);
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

fn record_event_author(room: &mut RoomState, event_id: &str, sender: &str) {
    if let Some(existing) = room.event_authors.iter_mut().find(|ea| ea.event_id == event_id) {
        existing.sender = sender.to_string();
        return;
    }
    room.event_authors.push(EventAuthor {
        event_id: event_id.to_string(),
        sender: sender.to_string(),
    });
    if room.event_authors.len() > EVENT_AUTHORS_CAP {
        let drop_count = room.event_authors.len() - EVENT_AUTHORS_CAP;
        room.event_authors.drain(..drop_count);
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

fn collect_delivery_fact_lines<'a>(deliveries: &'a [ChatDelivery]) -> Vec<FactLine<'a>> {
    let mut lines: Vec<FactLine<'a>> = Vec::new();
    let mut push_unique = |sender: &'a str, room: &'a str, at_ms: u64| {
        if !lines.iter().any(|held| held.room == room && held.sender == sender && held.at_ms == at_ms) {
            lines.push(FactLine { sender, room, at_ms });
        }
    };
    for delivery in deliveries {
        let room = delivery.room_alias.as_str();
        for ctx in &delivery.context {
            push_unique(&ctx.sender, room, ctx.at_unix_ms);
        }
        push_unique(&delivery.sender, room, delivery.at_unix_ms);
    }
    lines.sort_by_key(|line| line.at_ms);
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
    write_restricted_file(&tmp, json.as_bytes())?;
    fs::rename(&tmp, path).with_context(|| format!("failed to rename {} to {}", tmp.display(), path.display()))?;
    sync_parent_dir(path)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn sync_parent_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(parent)
        .with_context(|| format!("failed to open parent dir {} for fsync", parent.display()))?;
    dir.sync_all()
        .with_context(|| format!("failed to fsync parent dir {}", parent.display()))?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn sync_parent_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn write_restricted_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let _ = fs::remove_file(path);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("failed to create {}", path.display()))?;
    let write_res = (|| -> Result<()> {
        file.write_all(bytes).with_context(|| format!("failed to write {}", path.display()))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to chmod 0600 {}", path.display()))?;
        file.sync_all().with_context(|| format!("failed to fsync {}", path.display()))?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(path);
        return Err(err);
    }
    Ok(())
}

#[cfg(not(unix))]
fn write_restricted_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .with_context(|| format!("failed to create {}", path.display()))?;
    file.write_all(bytes).with_context(|| format!("failed to write {}", path.display()))?;
    file.sync_all().with_context(|| format!("failed to fsync {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    #[cfg(unix)]
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::chat_client::{
        Basis, ChatFetchReceipt, ChatFetchRequest, ChatKickReceipt, ChatOpenDirectReceipt,
        ChatPending, ChatRedactReceipt, ChatSendReceipt, ContextLine, Form, ReplyLink,
    };

    struct MockChat {
        pending_replies: RefCell<VecDeque<Result<ChatPending>>>,
        send_replies: RefCell<VecDeque<Result<ChatSendReceipt>>>,
        open_replies: RefCell<VecDeque<Result<ChatOpenDirectReceipt>>>,
        redact_replies: RefCell<VecDeque<Result<ChatRedactReceipt>>>,
        kick_replies: RefCell<VecDeque<Result<ChatKickReceipt>>>,
        ack_replies: RefCell<VecDeque<Result<()>>>,
        acks: RefCell<Vec<u64>>,
        reads: RefCell<Vec<ChatRead>>,
        sent: RefCell<Vec<ChatSendRequest>>,
        opened: RefCell<Vec<ChatOpenDirectRequest>>,
        redacted: RefCell<Vec<ChatRedactRequest>>,
        kicked: RefCell<Vec<ChatKickRequest>>,
    }

    impl MockChat {
        fn new() -> Self {
            Self {
                pending_replies: RefCell::new(VecDeque::new()),
                send_replies: RefCell::new(VecDeque::new()),
                open_replies: RefCell::new(VecDeque::new()),
                redact_replies: RefCell::new(VecDeque::new()),
                kick_replies: RefCell::new(VecDeque::new()),
                ack_replies: RefCell::new(VecDeque::new()),
                acks: RefCell::new(Vec::new()),
                reads: RefCell::new(Vec::new()),
                sent: RefCell::new(Vec::new()),
                opened: RefCell::new(Vec::new()),
                redacted: RefCell::new(Vec::new()),
                kicked: RefCell::new(Vec::new()),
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
        fn redact(&self, request: &ChatRedactRequest) -> Result<ChatRedactReceipt> {
            self.redacted.borrow_mut().push(request.clone());
            self.redact_replies.borrow_mut().pop_front().expect("queued redact reply")
        }
        fn kick(&self, request: &ChatKickRequest) -> Result<ChatKickReceipt> {
            self.kicked.borrow_mut().push(request.clone());
            self.kick_replies.borrow_mut().pop_front().expect("queued kick reply")
        }
        fn ack(&self, through_seq: u64) -> Result<()> {
            self.acks.borrow_mut().push(through_seq);
            match self.ack_replies.borrow_mut().pop_front() {
                Some(reply) => reply,
                None => Ok(()),
            }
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
            mod_rooms: Vec::new(),
            mod_audit_room: None,
            protected_users: Vec::new(),
            daily_mod_cap: None,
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
        assert!(p.stdout.contains("$ev1") && !p.stdout.contains("backstop"), "{}", p.stdout);
        assert_eq!(engine.chat().acks.borrow().as_slice(), &[1]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let state_mode = fs::metadata(dir.path().join(STATE_FILE)).unwrap().permissions().mode() & 0o777;
            assert_eq!(state_mode, 0o600);
        }

        // Empty pending with ack=true must not re-ack; unacked pending must not ack at all.
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![],
            tail: None,
            tail_gaps: vec![],
        }));
        let empty_ack = engine.handle(Request::Pending { ack: true }, t0 + 1100).unwrap();
        assert_eq!(empty_ack.exit, 0);
        assert!(!empty_ack.stdout.contains("acked"), "{}", empty_ack.stdout);
        assert_eq!(engine.chat().acks.borrow().as_slice(), &[1]);

        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![delivery(2, "#swarm:gamecult.org", "$ev1b", "@meta:gamecult.org", t0 + 1200, "h2")],
            tail: None,
            tail_gaps: vec![],
        }));
        let no_ack = engine.handle(Request::Pending { ack: false }, t0 + 1200).unwrap();
        assert_eq!(no_ack.exit, 0);
        assert!(!no_ack.stdout.contains("acked"), "{}", no_ack.stdout);
        assert_eq!(engine.chat().acks.borrow().as_slice(), &[1]);
        assert_eq!(engine.state.after_seq, 1);

        // RoomMoved using room_id alias proves alias mapping was recorded on pending, refuses say exit 1 with newer IDs, and does NOT advance seen_event_id.
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: None,
            refusal: Some(Refusal::RoomMoved),
            newer: vec!["$ev2".into(), "$ev3".into()],
        }));
        let moved = engine
            .handle(
                Request::Say { room: "!#swarm:gamecult.org:gamecult.org".into(), text: Some("reply".into()), resend: None, pose: None },
                t0 + 2000,
            )
            .unwrap();
        assert_eq!(moved.exit, 1);
        assert!(moved.stdout.contains("RoomMoved") && moved.stdout.contains("$ev2,$ev3"), "{}", moved.stdout);
        assert_eq!(engine.chat().sent.borrow().last().unwrap().request_id, format!("mc-{}-1", t0 + 2000));
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis { seen_event_id: Some("$ev1b".into()), since_unix_ms: t0 })
        );
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$ev1b")
        );

        // tail filters out other rooms and formats lines, newlines, timestamps, and matching tail_gaps.
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![],
            tail: Some(vec![
                TailLine {
                    room: "#other:gamecult.org".into(),
                    event_id: "$other1".into(),
                    at_unix_ms: t0 + 2400,
                    sender: "@meta:gamecult.org".into(),
                    form: Form::Message,
                    basis: None,
                    body: "skip me".into(),
                    reply_to: ReplyLink::Absent,
                },
                TailLine {
                    room: "#swarm:gamecult.org".into(),
                    event_id: "$ev3".into(),
                    at_unix_ms: t0 + 2500,
                    sender: "@meta:gamecult.org".into(),
                    form: Form::Message,
                    basis: None,
                    body: "later\nline2".into(),
                    reply_to: ReplyLink::Absent,
                },
            ]),
            tail_gaps: vec!["#other:gamecult.org".into(), "#swarm:gamecult.org".into()],
        }));
        let tailed = engine.handle(Request::Tail { room: Some("!#swarm:gamecult.org:gamecult.org".into()) }, t0 + 2600).unwrap();
        assert_eq!(tailed.exit, 0);
        assert!(
            tailed.stdout.contains("tail room=#swarm:gamecult.org event=$ev3 at=")
                && tailed.stdout.contains("T")
                && tailed.stdout.contains("body=later\\nline2")
                && tailed.stdout.contains("tail_gap #swarm:gamecult.org")
                && !tailed.stdout.contains("$other1")
                && !tailed.stdout.contains("tail_gap #other:gamecult.org"),
            "{}",
            tailed.stdout
        );
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$ev3")
        );
        assert_eq!(engine.state.rooms.get("#other:gamecult.org").and_then(|r| r.seen_event_id.as_deref()), None);

        // 3. NoAnswer leaves unsettled 1800s pending_send blocking second say until --resend.
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: None,
            refusal: Some(Refusal::SendFailed),
            newer: vec![],
        }));
        let no_ans = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("first try".into()), resend: None, pose: None },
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
        assert_eq!(pending_id, format!("mc-{}-2", t0 + 3000));

        // Second say inside 1800s (beyond 2.8s AND at exact UNSETTLED_WINDOW_MS - 1) is blocked.
        for dt in [5000_u64, UNSETTLED_WINDOW_MS - 1] {
            let blocked = engine
                .handle(
                    Request::Say { room: "#swarm:gamecult.org".into(), text: Some("second".into()), resend: None, pose: None },
                    t0 + 3000 + dt,
                )
                .unwrap();
            assert_eq!(blocked.exit, 1, "dt={dt}: {}", blocked.stdout);
            assert!(blocked.stdout.contains("room_unsettled"), "{}", blocked.stdout);
        }

        // --resend settles it and increments daily_says (1/2).
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: pending_id.clone(),
            event_id: Some("$ev4".into()),
            refusal: None,
            newer: vec![],
        }));
        let resent = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: None, resend: Some(pending_id.clone()), pose: None },
                t0 + 5000,
            )
            .unwrap();
        assert_eq!(resent.exit, 0);
        assert!(resent.stdout.contains("$ev4"), "{}", resent.stdout);
        assert!(engine.chat().sent.borrow().last().unwrap().resend);

        // 4. MIND_RUN_BACKSTOP consecutive Mind lines within 30m EXCHANGE_MINUTES trigger MIND_RUN_BACKSTOP.
        // $ev4 from @nibu is at t0+5000 (1 Mind line). Add (MIND_RUN_BACKSTOP - 1) more Mind lines spaced 10_000ms apart.
        let extra_minds: Vec<ChatDelivery> = (1..MIND_RUN_BACKSTOP)
            .map(|i| {
                let sender = if i % 2 == 1 { "@eureka:gamecult.org" } else { "@nibu:gamecult.org" };
                delivery(
                    (i as u64) + 2,
                    "#swarm:gamecult.org",
                    &format!("$ev{}", i + 4),
                    sender,
                    t0 + 5_000 + (i as u64) * 10_000,
                    &format!("m{}", i + 1),
                )
            })
            .collect();
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: extra_minds,
            tail: None,
            tail_gaps: vec![],
        }));
        let p2 = engine.handle(Request::Pending { ack: false }, t0 + 365_500).unwrap();
        assert!(p2.stdout.contains("MIND_RUN_BACKSTOP"), "{}", p2.stdout);
        let backstopped = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("mind line past backstop".into()), resend: None, pose: None },
                t0 + 366_000,
            )
            .unwrap();
        assert_eq!(backstopped.exit, 1);
        assert!(backstopped.stdout.contains("mind_run_backstop"), "{}", backstopped.stdout);

        // 5. UTC daily cap (2/2) blocks both say (in another room) and open-direct;
        //    next_send_seq advances past 2 (to 3) on open-direct and 4 on next say.
        engine.chat().open_replies.borrow_mut().push_back(Ok(ChatOpenDirectReceipt {
            request_id: "od".into(),
            outcome: DirectOutcome::Opened,
            room_id: Some("!dm:gamecult.org".into()),
            event_id: Some("$dm1".into()),
        }));
        let dm_ok = engine
            .handle(
                Request::OpenDirect { user: "@meta:gamecult.org".into(), text: "hello".into(), pose: None },
                t0 + 370_000,
            )
            .unwrap();
        assert_eq!(dm_ok.exit, 0);
        assert_eq!(engine.chat().opened.borrow().last().unwrap().request_id, format!("od-{}-3", t0 + 370_000));

        let say_capped = engine
            .handle(
                Request::Say { room: "#other:gamecult.org".into(), text: Some("over cap".into()), resend: None, pose: None },
                t0 + 371_000,
            )
            .unwrap();
        assert_eq!(say_capped.exit, 1);
        assert!(say_capped.stdout.contains("daily_cap"), "{}", say_capped.stdout);

        let dm_capped = engine
            .handle(
                Request::OpenDirect { user: "@meta:gamecult.org".into(), text: "over cap".into(), pose: None },
                t0 + 372_000,
            )
            .unwrap();
        assert_eq!(dm_capped.exit, 1);
        assert!(dm_capped.stdout.contains("daily_cap"), "{}", dm_capped.stdout);

        // 6. mark-read / open-direct blank validation, valid mark-read, ack, and status round-trip.
        for bad_req in [
            Request::MarkRead { room: " ".into(), event: "$ev7".into(), at_unix_ms: 1 },
            Request::MarkRead { room: "#swarm:gamecult.org".into(), event: " ".into(), at_unix_ms: 1 },
            Request::OpenDirect { user: " ".into(), text: "hi".into(), pose: None },
            Request::OpenDirect { user: "@meta:gamecult.org".into(), text: " ".into(), pose: None },
        ] {
            let bad = engine.handle(bad_req, t0 + 372_050).unwrap();
            assert_eq!(bad.exit, 2, "{}", bad.stderr);
        }

        let rd = engine
            .handle(
                Request::MarkRead { room: "!#swarm:gamecult.org:gamecult.org".into(), event: "$ev7".into(), at_unix_ms: t0 + 365_000 },
                t0 + 372_100,
            )
            .unwrap();
        assert_eq!(rd.exit, 0);
        assert_eq!(engine.chat().reads.borrow().last().unwrap().persona, "nibu");

        let ak = engine.handle(Request::Ack { through: 5 }, t0 + 372_200).unwrap();
        assert_eq!(ak.exit, 0);
        assert_eq!(engine.state.after_seq, 5);

        let st = engine.handle(Request::Status {}, t0 + 372_300).unwrap();
        assert_eq!(st.exit, 0);
        assert!(st.stdout.contains("after_seq 5") && st.stdout.contains("daily_says 2/2"), "{}", st.stdout);

        // 7. Reloading from chat-gate.json preserves cursors & refuses wrong instance;
        //    next UTC day resets daily cap, and 30m silence resets MIND_RUN_BACKSTOP.
        let mut wrong_cfg = cfg(dir.path(), Some(2));
        wrong_cfg.instance = Slug("eureka".into());
        assert!(Engine::open(wrong_cfg, MockChat::new(), t0 + 373_000).is_err());

        let t_next_day = t0 + 24 * 3600 * 1000 + 1000;
        let mock2 = MockChat::new();
        mock2.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$ev8".into()),
            refusal: None,
            newer: vec![],
        }));
        let mut reloaded = Engine::open(cfg(dir.path(), Some(2)), mock2, t_next_day).unwrap();
        assert_eq!(reloaded.state.after_seq, 5);
        let after_silence = reloaded
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("after silence".into()), resend: None, pose: None },
                t_next_day,
            )
            .unwrap();
        assert_eq!(after_silence.exit, 0, "{}", after_silence.stdout);
        assert_eq!(reloaded.chat().sent.borrow().last().unwrap().request_id, format!("mc-{t_next_day}-4"));

        // 8. Unsettled pending_send expires past 1800s allowing fresh say, while --resend refuses.
        reloaded.chat().send_replies.borrow_mut().push_back(Err(anyhow!("socket timeout")));
        let timed_out = reloaded
            .handle(
                Request::Say { room: "#exp:gamecult.org".into(), text: Some("lost".into()), resend: None, pose: None },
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
                Request::Say { room: "#exp:gamecult.org".into(), text: None, resend: Some(exp_id), pose: None },
                t_expired,
            )
            .unwrap();
        assert_eq!(late_resend.exit, 1);
        assert!(late_resend.stdout.contains("ResendUnknown"), "{}", late_resend.stdout);

        // Fresh say at EXACT UNSETTLED_WINDOW_MS boundary succeeds even while pending_send is still stored.
        reloaded.chat().send_replies.borrow_mut().push_back(Err(anyhow!("socket timeout")));
        let timed_out_exact = reloaded
            .handle(
                Request::Say { room: "#exp2:gamecult.org".into(), text: Some("lost2".into()), resend: None, pose: None },
                t_expired + 100,
            )
            .unwrap();
        assert_eq!(timed_out_exact.exit, 3);
        reloaded.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$ev9".into()),
            refusal: None,
            newer: vec![],
        }));
        let fresh_after_exp = reloaded
            .handle(
                Request::Say { room: "#exp2:gamecult.org".into(), text: Some("fresh".into()), resend: None, pose: None },
                t_expired + 100 + UNSETTLED_WINDOW_MS,
            )
            .unwrap();
        assert_eq!(fresh_after_exp.exit, 0, "{}", fresh_after_exp.stdout);
    }

    #[test]
    fn context_dedupe_batch_backstop_own_sender_inclusion_and_room_lines_cap() {
        use crate::chat_client::ContextLine;

        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_765_100_000_000_u64;

        // 1. config.minds omits own_sender: all_minds includes own_sender (no duplicate if absent);
        //    3 distinct Mind lines (with shared context across 2 deliveries) must NOT hit backstop,
        //    while 4 Mind lines in one batch followed by a human line MUST trigger batch_hit_backstop.
        let mut own_omitted = cfg(dir.path(), None);
        own_omitted.minds = vec!["@eureka:gamecult.org".into()];
        let mut eng = Engine::open(own_omitted, MockChat::new(), t0).unwrap();

        let shared_ctx = vec![
            ContextLine { sender: "@nibu:gamecult.org".into(), at_unix_ms: t0 + 1000, text: "c1".into() },
            ContextLine { sender: "@eureka:gamecult.org".into(), at_unix_ms: t0 + 1000, text: "c2".into() },
            ContextLine { sender: "@meta:gamecult.org".into(), at_unix_ms: t0 + 2000, text: "c3".into() },
        ];
        let mut d_overlap = delivery(1, "#dedupe:gamecult.org", "$d1", "@nibu:gamecult.org", t0 + 1000, "real c1");
        d_overlap.context = shared_ctx.clone();
        let d_human_ctx = delivery(2, "#dedupe:gamecult.org", "$d0", "@meta:gamecult.org", t0 + 1000, "human same ts");
        let mut d_third = delivery(3, "#dedupe:gamecult.org", "$d2", "@nibu:gamecult.org", t0 + 2500, "m3");
        d_third.context = vec![
            ContextLine { sender: "@nibu:gamecult.org".into(), at_unix_ms: t0 + 1000, text: "c1".into() },
            ContextLine { sender: "@nibu:gamecult.org".into(), at_unix_ms: t0 + 2500, text: "c4".into() },
        ];
        let mut d_after_ctx = delivery(4, "#dedupe:gamecult.org", "$d2b", "@nibu:gamecult.org", t0 + 2500, "real m3");
        d_after_ctx.context = vec![ContextLine { sender: "@nibu:gamecult.org".into(), at_unix_ms: t0 + 3000, text: "c5".into() }];
        // Same timestamp + sender in another room + distinct sender @meta at same timestamp in #dedupe:
        let d_other_room = delivery(5, "#b:gamecult.org", "$b1", "@nibu:gamecult.org", t0 + 1000, "other room");
        let d_human_same_ts = delivery(6, "#dedupe:gamecult.org", "$h1", "@meta:gamecult.org", t0 + 2500, "human");
        eng.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![d_overlap, d_human_ctx, d_third, d_after_ctx, d_other_room, d_human_same_ts],
            tail: None,
            tail_gaps: vec![],
        }));
        let no_bs = eng.handle(Request::Pending { ack: true }, t0 + 4000).unwrap();
        assert!(!no_bs.stdout.contains("backstop"), "3 distinct Mind lines must not backstop: {}", no_bs.stdout);
        // Ensure real deliveries replace matching ctx:... entries while preserving distinct senders/timestamps.
        let dedupe_lines = &eng.state.rooms.get("#dedupe:gamecult.org").unwrap().lines;
        let ids: Vec<&str> = dedupe_lines.iter().map(|l| l.event_id.as_str()).collect();
        assert!(ids.contains(&"$d1") && ids.contains(&"$d0") && ids.contains(&"$d2b") && ids.contains(&"$h1"), "{ids:?}");
        assert!(ids.contains(&format!("ctx:{}:@eureka:gamecult.org", t0 + 1000).as_str()), "{ids:?}");
        assert!(ids.contains(&format!("ctx:{}:@meta:gamecult.org", t0 + 2000).as_str()), "{ids:?}");
        assert!(ids.contains(&format!("ctx:{}:@nibu:gamecult.org", t0 + 3000).as_str()), "{ids:?}");
        assert!(!ids.contains(&format!("ctx:{}:@nibu:gamecult.org", t0 + 1000).as_str()), "{ids:?}");
        assert!(!ids.contains(&format!("ctx:{}:@nibu:gamecult.org", t0 + 2500).as_str()), "{ids:?}");

        // 2. Batch with MIND_RUN_BACKSTOP Mind lines in #b followed by human line -> batch_hit_backstop fires
        //    even though trailing_mind_run in #b is 0! Putting an identical (sender, ts) in #other2
        //    and a second Mind sender at the same ts in #b kills room/sender/at_ms predicate mutants.
        let mut batch_deliveries = vec![
            delivery(5, "#other2:gamecult.org", "$o1", "@nibu:gamecult.org", t0 + 130_000, "other"),
            delivery(6, "#b:gamecult.org", "$b2", "@nibu:gamecult.org", t0 + 130_000, "m1"),
            delivery(7, "#b:gamecult.org", "$b3", "@eureka:gamecult.org", t0 + 130_000, "m2"),
        ];
        for i in 2..MIND_RUN_BACKSTOP {
            let sender = if i % 2 == 0 { "@nibu:gamecult.org" } else { "@eureka:gamecult.org" };
            batch_deliveries.push(delivery(
                6 + i as u64,
                "#b:gamecult.org",
                &format!("$bm{i}"),
                sender,
                t0 + 130_000 + ((i as u64) - 1) * 10_000,
                &format!("m{}", i + 1),
            ));
        }
        let human_seq = 6 + MIND_RUN_BACKSTOP as u64;
        batch_deliveries.push(delivery(
            human_seq,
            "#b:gamecult.org",
            "$b5",
            "@meta:gamecult.org",
            t0 + 380_000,
            "human break",
        ));
        eng.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: batch_deliveries,
            tail: None,
            tail_gaps: vec![],
        }));
        let batch_bs = eng.handle(Request::Pending { ack: true }, t0 + 381_000).unwrap();
        assert!(batch_bs.stdout.contains("MIND_RUN_BACKSTOP"), "{}", batch_bs.stdout);

        // 2b. Human break in #hbreak at the exact same (sender, ts) as a prior human line in #other_h
        //     must NOT be deduped across rooms (kills held.room == room -> !=).
        let mut hbreak_deliveries = Vec::new();
        let mut seq = human_seq + 1;
        for i in 0..(MIND_RUN_BACKSTOP - 1) {
            let sender = if i % 2 == 0 { "@nibu:gamecult.org" } else { "@eureka:gamecult.org" };
            hbreak_deliveries.push(delivery(
                seq,
                "#hbreak:gamecult.org",
                &format!("$hb{i}"),
                sender,
                t0 + 400_000 + (i as u64) * 500,
                "m",
            ));
            seq += 1;
        }
        hbreak_deliveries.push(delivery(seq, "#other_h:gamecult.org", "$oh1", "@meta:gamecult.org", t0 + 415_000, "other human"));
        seq += 1;
        hbreak_deliveries.push(delivery(seq, "#hbreak:gamecult.org", "$hb_human", "@meta:gamecult.org", t0 + 415_000, "human break"));
        seq += 1;
        hbreak_deliveries.push(delivery(seq, "#hbreak:gamecult.org", "$hb_post1", "@nibu:gamecult.org", t0 + 420_000, "m_post1"));
        seq += 1;
        hbreak_deliveries.push(delivery(seq, "#hbreak:gamecult.org", "$hb_post2", "@eureka:gamecult.org", t0 + 425_000, "m_post2"));
        seq += 1;
        hbreak_deliveries.push(delivery(seq, "#hbreak:gamecult.org", "$hb_final", "@meta:gamecult.org", t0 + 430_000, "final human"));
        eng.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: hbreak_deliveries,
            tail: None,
            tail_gaps: vec![],
        }));
        let broken_by_human = eng.handle(Request::Pending { ack: true }, t0 + 431_000).unwrap();
        assert!(!broken_by_human.stdout.contains("backstop"), "human break in #hbreak must reset run: {}", broken_by_human.stdout);

        // 3. Pushing 35 lines into a room caps stored history at ROOM_LINES_CAP (32), keeping newest.
        let many: Vec<ChatDelivery> = (0..35_u64)
            .map(|i| delivery(seq + 1 + i, "#cap:gamecult.org", &format!("$c{i}"), "@meta:gamecult.org", t0 + 500_000 + i * 1000, "x"))
            .collect();
        eng.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: many,
            tail: None,
            tail_gaps: vec![],
        }));
        let cap_ans = eng.handle(Request::Pending { ack: true }, t0 + 600_000).unwrap();
        assert_eq!(cap_ans.exit, 0);
        let kept = &eng.state.rooms.get("#cap:gamecult.org").unwrap().lines;
        assert_eq!(kept.len(), ROOM_LINES_CAP);
        assert_eq!(kept[0].event_id, "$c3");
        assert_eq!(kept[ROOM_LINES_CAP - 1].event_id, "$c34");
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_gate_forces_instance_persona_and_0600_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("nested").join("gate.sock");
        let mock = MockChat::new();
        let t0 = 1_765_000_000_000_u64;
        mock.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$s1".into()),
            refusal: None,
            newer: vec![],
        }));
        mock.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$s2".into()),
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
            fn redact(&self, r: &ChatRedactRequest) -> Result<ChatRedactReceipt> { self.0.redact(r) }
            fn kick(&self, r: &ChatKickRequest) -> Result<ChatKickReceipt> { self.0.kick(r) }
            fn ack(&self, t: u64) -> Result<()> { self.0.ack(t) }
            fn read(&self, r: &ChatRead) -> Result<()> { self.0.read(r) }
        }

        let sock_srv = sock.clone();
        let state_dir = dir.path().join("state");
        let handle = std::thread::spawn(move || {
            socket::serve(cfg(&state_dir, None), SpyChat(mock, recorded_clone), &sock_srv, || t0, Some(2)).unwrap();
        });
        for _ in 0..300 {
            if sock.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(sock.exists(), "socket did not bind in time");
        let mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(fs::read_dir(sock.parent().unwrap()).unwrap().count(), 1);

        // Request > 2048 bytes catches MAX_LINE_BYTES (1024 * 1024 vs 1024 + 1024).
        let big_text = "a".repeat(4096);
        let ans1 = call_socket(
            &sock,
            &Request::Say { room: "#swarm:gamecult.org".into(), text: Some(big_text), resend: None, pose: None },
        )
        .unwrap();
        assert_eq!(ans1.exit, 0);
        assert!(ans1.stdout.contains("Posted $s1"), "{}", ans1.stdout);

        // Second request exercises max_requests = Some(2) boundary (0+1 < 2, 1+1 >= 2).
        let ans2 = call_socket(
            &sock,
            &Request::Say { room: "#swarm:gamecult.org".into(), text: Some("second".into()), resend: None, pose: None },
        )
        .unwrap();
        assert_eq!(ans2.exit, 0);
        assert!(ans2.stdout.contains("Posted $s2"), "{}", ans2.stdout);

        for _ in 0..100 {
            if handle.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(handle.is_finished(), "socket::serve did not stop after max_requests");
        handle.join().unwrap();
        assert_eq!(recorded_persona.lock().unwrap().as_str(), "nibu");

        // serve_gate fails loudly when socket parent is an existing regular file.
        let regular_file = dir.path().join("not-a-dir");
        fs::write(&regular_file, b"x").unwrap();
        assert!(serve_gate(cfg(&dir.path().join("bad-state"), None), MockChat::new(), &regular_file.join("gate.sock"), || t0).is_err());
    }

    #[test]
    fn pending_ack_failure_leaves_state_and_seen_untouched() {
        use crate::chat_client::ContextLine;

        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_765_200_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), None), MockChat::new(), t0).unwrap();
        let state_before = fs::read_to_string(dir.path().join(STATE_FILE)).unwrap();

        let mut deliv = delivery(7, "#swarm:gamecult.org", "$ev_unshown", "@meta:gamecult.org", t0 + 1000, "secret");
        deliv.context.push(ContextLine { sender: "@meta:gamecult.org".into(), at_unix_ms: t0 + 500, text: "ctx".into() });
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![deliv.clone()],
            tail: None,
            tail_gaps: vec![],
        }));
        engine.chat().ack_replies.borrow_mut().push_back(Err(anyhow!("simulated rudp ack timeout")));

        let failed = engine.handle(Request::Pending { ack: true }, t0 + 1000).unwrap();
        assert_eq!(failed.exit, 3);
        assert!(failed.stdout.is_empty(), "{}", failed.stdout);
        assert!(failed.stderr.contains("simulated rudp ack timeout"), "{}", failed.stderr);
        assert_eq!(engine.state.after_seq, 0);
        assert!(engine.state.aliases.is_empty());
        assert!(engine.state.rooms.is_empty());
        assert_eq!(fs::read_to_string(dir.path().join(STATE_FILE)).unwrap(), state_before);

        // Follow-on say must NOT carry $ev_unshown in SendBasis.
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$sent_clean".into()),
            refusal: None,
            newer: vec![],
        }));
        let clean_say = engine
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: Some("hi".into()), resend: None, pose: None }, t0 + 1500)
            .unwrap();
        assert_eq!(clean_say.exit, 0);
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis { seen_event_id: None, since_unix_ms: t0 })
        );

        // Once ack succeeds, the delivery IS displayed, recorded, and acked.
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![deliv],
            tail: None,
            tail_gaps: vec![],
        }));
        let ok = engine.handle(Request::Pending { ack: true }, t0 + 2000).unwrap();
        assert_eq!(ok.exit, 0);
        assert!(ok.stdout.contains("$ev_unshown") && ok.stdout.contains("acked 7"), "{}", ok.stdout);
        assert_eq!(engine.state.after_seq, 7);
        assert_eq!(
            engine.state.aliases.get("!#swarm:gamecult.org:gamecult.org").map(String::as_str),
            Some("#swarm:gamecult.org")
        );
        let room = engine.state.rooms.get("#swarm:gamecult.org").unwrap();
        assert_eq!(room.seen_event_id.as_deref(), Some("$ev_unshown"));
        assert!(room.lines.iter().any(|l| l.event_id == "$ev_unshown"));
    }

    #[test]
    fn resend_not_sent_preserves_unsettled_pending_send_until_settled() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_765_300_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), None), MockChat::new(), t0).unwrap();

        // 1. Initial say gets SendFailed -> pending_send stays unsettled.
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: None,
            refusal: Some(Refusal::SendFailed),
            newer: vec![],
        }));
        let first = engine
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: Some("one".into()), resend: None, pose: None }, t0 + 1000)
            .unwrap();
        assert_eq!(first.exit, 3);
        let req_id = format!("mc-{}-1", t0 + 1000);

        // 2. --resend returning Refusal::NotSent (both via receipt and via MouthRefused) must NOT clear pending_send.
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: req_id.clone(),
            event_id: None,
            refusal: Some(Refusal::NotSent),
            newer: vec![],
        }));
        let resend_receipt = engine
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: None, resend: Some(req_id.clone()), pose: None }, t0 + 2000)
            .unwrap();
        assert_eq!(resend_receipt.exit, 3);
        assert!(resend_receipt.stderr.contains("NotSent") && resend_receipt.stderr.contains(&req_id), "{}", resend_receipt.stderr);

        let fresh_blocked = engine
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: Some("dup".into()), resend: None, pose: None }, t0 + 3000)
            .unwrap();
        assert_eq!(fresh_blocked.exit, 1, "{}", fresh_blocked.stdout);
        assert!(fresh_blocked.stdout.contains("room_unsettled"), "{}", fresh_blocked.stdout);
        assert_eq!(engine.chat().sent.borrow().len(), 2);

        engine.chat().send_replies.borrow_mut().push_back(Err(anyhow::Error::from(MouthRefused(Refusal::NotSent))));
        let resend_err = engine
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: None, resend: Some(req_id.clone()), pose: None }, t0 + 4000)
            .unwrap();
        assert_eq!(resend_err.exit, 3);
        assert!(resend_err.stderr.contains("NotSent") && resend_err.stderr.contains(&req_id), "{}", resend_err.stderr);

        // Reloading from disk confirms pending_send stayed persisted as unsettled.
        let mut reloaded = Engine::open(cfg(dir.path(), None), MockChat::new(), t0 + 5000).unwrap();
        let still_blocked = reloaded
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: Some("dup2".into()), resend: None, pose: None }, t0 + 5000)
            .unwrap();
        assert_eq!(still_blocked.exit, 1, "{}", still_blocked.stdout);
        assert!(still_blocked.stdout.contains("room_unsettled"), "{}", still_blocked.stdout);

        // Resend succeeds -> settles pending_send.
        reloaded.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: req_id.clone(),
            event_id: Some("$ev_ok".into()),
            refusal: None,
            newer: vec![],
        }));
        let settled = reloaded
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: None, resend: Some(req_id), pose: None }, t0 + 6000)
            .unwrap();
        assert_eq!(settled.exit, 0);
        assert!(reloaded.state.rooms.get("#swarm:gamecult.org").unwrap().pending_send.is_none());

        // Non-resend say returning Refusal::NotSent DOES clear pending_send so a fresh say works.
        reloaded.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: None,
            refusal: Some(Refusal::NotSent),
            newer: vec![],
        }));
        let initial_not_sent = reloaded
            .handle(Request::Say { room: "#swarm:gamecult.org".into(), text: Some("not sent".into()), resend: None, pose: None }, t0 + 7000)
            .unwrap();
        assert_eq!(initial_not_sent.exit, 1);
        assert_eq!(initial_not_sent.stdout, "Refused NotSent");
        assert!(reloaded.state.rooms.get("#swarm:gamecult.org").unwrap().pending_send.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn status_rejects_unknown_fields_and_socket_enforces_peer_uid() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        use std::os::unix::net::UnixStream;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("gate.sock");
        fs::write(&sock, b"stale").unwrap();
        let state_dir = dir.path().join("state");
        let t0 = 1_765_400_000_000_u64;

        let sock_srv = sock.clone();
        let state_srv = state_dir.clone();
        let handle = std::thread::spawn(move || {
            socket::serve(cfg(&state_srv, None), MockChat::new(), &sock_srv, || t0, Some(2)).unwrap();
        });
        for _ in 0..300 {
            if fs::symlink_metadata(&sock).is_ok_and(|m| m.file_type().is_socket() && m.permissions().mode() & 0o777 == 0o600) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
        // Send raw JSON with unknown field on status -> rejected with exit 2.
        let mut raw = UnixStream::connect(&sock).unwrap();
        writeln!(raw, r#"{{"op":"status","persona":"eureka"}}"#).unwrap();
        raw.flush().unwrap();
        let mut resp = String::new();
        BufReader::new(raw).read_line(&mut resp).unwrap();
        let bad_status: Answer = serde_json::from_str(&resp).unwrap();
        assert_eq!(bad_status.exit, 2, "{bad_status:?}");
        assert!(bad_status.stdout.is_empty());
        assert!(bad_status.stderr.contains("unknown field `persona`"), "{}", bad_status.stderr);

        // Valid Request::Status {} succeeds over the socket.
        let good_status = call_socket(&sock, &Request::Status {}).unwrap();
        assert_eq!(good_status.exit, 0);
        assert!(good_status.stdout.contains("instance nibu"), "{}", good_status.stdout);
        handle.join().unwrap();

        // Peer-UID guard refuses mismatched uid before reading a single byte, and admits matching uid.
        let mut eng = Engine::open(cfg(&dir.path().join("peer-state"), None), MockChat::new(), t0).unwrap();
        let my_uid = rustix::process::geteuid().as_raw();
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(client, "not-even-json").unwrap();
        client.flush().unwrap();
        let refused = socket::handle_stream(&mut eng, &server, my_uid.wrapping_add(1), &|| t0);
        assert_eq!(refused.exit, 1, "{refused:?}");
        assert!(refused.stdout.contains("Refused PeerUid"), "{}", refused.stdout);

        let (mut ok_client, ok_server) = UnixStream::pair().unwrap();
        writeln!(ok_client, r#"{{"op":"status"}}"#).unwrap();
        ok_client.flush().unwrap();
        let admitted = socket::handle_stream(&mut eng, &ok_server, my_uid, &|| t0);
        assert_eq!(admitted.exit, 0, "{admitted:?}");
        assert!(admitted.stdout.contains("instance nibu"), "{}", admitted.stdout);
    }

    #[test]
    fn host_engine_methods_and_client_shown_tracking() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_765_500_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), None), MockChat::new(), t0).unwrap();

        // 1. fetch_pending checks PersonaMismatch.
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "eureka".into(),
            deliveries: vec![],
            tail: None,
            tail_gaps: vec![],
        }));
        assert!(engine.fetch_pending().is_err());

        // 2. record_deliveries with shown=false records room lines for backstop without advancing seen_event_id.
        let d1 = delivery(3, "#swarm:gamecult.org", "$ev_hidden", "@meta:gamecult.org", t0 + 1000, "chatter");
        engine.record_deliveries(std::slice::from_ref(&d1), false).unwrap();
        let room = engine.state.rooms.get("#swarm:gamecult.org").unwrap();
        assert_eq!(room.seen_event_id, None);
        assert_eq!(room.lines.len(), 1);
        assert_eq!(
            engine.state.aliases.get("!#swarm:gamecult.org:gamecult.org").map(String::as_str),
            Some("#swarm:gamecult.org")
        );

        // 3. record_deliveries with shown=true advances seen_event_id.
        let d2 = delivery(4, "#swarm:gamecult.org", "$ev_shown", "@meta:gamecult.org", t0 + 2000, "wake");
        engine.record_deliveries(std::slice::from_ref(&d2), true).unwrap();
        assert_eq!(engine.state.rooms.get("#swarm:gamecult.org").unwrap().seen_event_id.as_deref(), Some("$ev_shown"));

        // 4. ack_through skips <= after_seq and persists > after_seq.
        engine.ack_through(0).unwrap();
        assert!(engine.chat().acks.borrow().is_empty());
        engine.ack_through(4).unwrap();
        assert_eq!(*engine.chat().acks.borrow(), vec![4]);
        assert_eq!(engine.state.after_seq, 4);
        engine.ack_through(4).unwrap();
        assert_eq!(engine.chat().acks.borrow().len(), 1);

        // 5. Pending ack failure does NOT populate client_shown.
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![delivery(5, "#swarm:gamecult.org", "$ev_fail", "@meta:gamecult.org", t0 + 3000, "x")],
            tail: None,
            tail_gaps: vec![],
        }));
        engine.chat().ack_replies.borrow_mut().push_back(Err(anyhow!("ack fail")));
        assert_eq!(engine.handle(Request::Pending { ack: true }, t0 + 3000).unwrap().exit, 3);
        assert!(engine.take_client_shown().is_empty());

        // 6. Request::Pending and Request::Tail populate client_shown, drained by take_client_shown.
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![delivery(5, "#swarm:gamecult.org", "$ev_p1", "@meta:gamecult.org", t0 + 3000, "p1")],
            tail: None,
            tail_gaps: vec![],
        }));
        assert_eq!(engine.handle(Request::Pending { ack: false }, t0 + 3000).unwrap().exit, 0);
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![],
            tail: Some(vec![
                TailLine {
                    room: "#swarm:gamecult.org".into(),
                    event_id: "$ev_t1".into(),
                    at_unix_ms: t0 + 4000,
                    sender: "@meta:gamecult.org".into(),
                    form: Form::Message,
                    basis: Some(Basis::Room),
                    body: "tail".into(),
                    reply_to: ReplyLink::Absent,
                },
                TailLine {
                    room: "#other:gamecult.org".into(),
                    event_id: "$ev_t_skip".into(),
                    at_unix_ms: t0 + 4100,
                    sender: "@meta:gamecult.org".into(),
                    form: Form::Message,
                    basis: Some(Basis::Room),
                    body: "skip".into(),
                    reply_to: ReplyLink::Absent,
                },
            ]),
            tail_gaps: vec![],
        }));
        assert_eq!(engine.handle(Request::Tail { room: Some("#swarm:gamecult.org".into()) }, t0 + 4100).unwrap().exit, 0);
        let shown = engine.take_client_shown();
        assert_eq!(shown, BTreeSet::from(["$ev_p1".to_string(), "$ev_t1".to_string()]));
        assert!(engine.take_client_shown().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn bind_gate_and_serve_bound_share_engine_and_stop_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("gate.sock");
        let t0 = 1_765_600_000_000_u64;
        let engine = Arc::new(Mutex::new(Engine::open(cfg(dir.path(), None), MockChat::new(), t0).unwrap()));
        let listener = bind_gate(&sock).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let eng_srv = Arc::clone(&engine);
        let handle = std::thread::spawn(move || serve_bound(listener, &eng_srv, &stop_srv, || t0));

        let ans = call_socket(&sock, &Request::Status {}).unwrap();
        assert_eq!(ans.exit, 0);
        assert!(ans.stdout.contains("instance nibu"), "{}", ans.stdout);

        engine
            .lock()
            .unwrap()
            .record_deliveries(
                &[delivery(9, "#swarm:gamecult.org", "$ev9", "@meta:gamecult.org", t0 + 1000, "hi")],
                true,
            )
            .unwrap();
        let status_after = call_socket(&sock, &Request::Status {}).unwrap();
        assert!(status_after.stdout.contains("seen=$ev9"), "{}", status_after.stdout);

        stop.store(true, Ordering::Release);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn pose_passes_through_say_and_open_direct_persists_across_resend_and_rejects_bad_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_765_700_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), None), MockChat::new(), t0).unwrap();

        // 1. Invalid --pose on say and open-direct is rejected with zero chat calls.
        let bad_say = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("hi".into()), resend: None, pose: Some("../bad".into()) },
                t0 + 1000,
            )
            .unwrap();
        assert_eq!(bad_say.exit, 2);
        assert!(bad_say.stderr.contains("--pose must be a lowercase pose slug"), "{}", bad_say.stderr);

        let bad_dm = engine
            .handle(
                Request::OpenDirect { user: "@meta:gamecult.org".into(), text: "hi".into(), pose: Some("1bad".into()) },
                t0 + 1100,
            )
            .unwrap();
        assert_eq!(bad_dm.exit, 2);
        assert!(bad_dm.stderr.contains("--pose must be a lowercase pose slug"), "{}", bad_dm.stderr);

        // 2. --resend + --pose is rejected with zero chat calls.
        let resend_plus_pose = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: None, resend: Some("mc-1".into()), pose: Some("happy".into()) },
                t0 + 1200,
            )
            .unwrap();
        assert_eq!(resend_plus_pose.exit, 2);
        assert!(resend_plus_pose.stderr.contains("--pose cannot be combined with --resend"), "{}", resend_plus_pose.stderr);
        assert!(engine.chat().sent.borrow().is_empty());
        assert!(engine.chat().opened.borrow().is_empty());

        // 3. Explicit pose on say normalizes, persists into PendingSend, and survives --resend after reload.
        engine.chat().send_replies.borrow_mut().push_back(Err(anyhow!("socket timeout")));
        let first = engine
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: Some("hi".into()), resend: None, pose: Some(" Hood-Smug ".into()) },
                t0 + 2000,
            )
            .unwrap();
        assert_eq!(first.exit, 3);
        assert_eq!(engine.chat().sent.borrow().last().unwrap().pose.as_deref(), Some("hood-smug"));
        let req_id = engine
            .state
            .rooms
            .get("#swarm:gamecult.org")
            .and_then(|r| r.pending_send.as_ref())
            .unwrap()
            .request_id
            .clone();

        let mock2 = MockChat::new();
        mock2.send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: req_id.clone(),
            event_id: Some("$ev_pose_resend".into()),
            refusal: None,
            newer: vec![],
        }));
        let mut reloaded = Engine::open(cfg(dir.path(), None), mock2, t0 + 3000).unwrap();
        let resent = reloaded
            .handle(
                Request::Say { room: "#swarm:gamecult.org".into(), text: None, resend: Some(req_id), pose: None },
                t0 + 3000,
            )
            .unwrap();
        assert_eq!(resent.exit, 0);
        {
            let chat = reloaded.chat();
            let resent_req = chat.sent.borrow();
            assert!(resent_req[0].resend);
            assert_eq!(resent_req[0].pose.as_deref(), Some("hood-smug"));
        }

        // 4. Explicit pose on open_direct normalizes and forwards.
        reloaded.chat().open_replies.borrow_mut().push_back(Ok(ChatOpenDirectReceipt {
            request_id: "od".into(),
            outcome: DirectOutcome::Opened,
            room_id: Some("!dm:x".into()),
            event_id: Some("$dm1".into()),
        }));
        let dm = reloaded
            .handle(
                Request::OpenDirect { user: "@meta:gamecult.org".into(), text: "hello".into(), pose: Some(" Thinking ".into()) },
                t0 + 4000,
            )
            .unwrap();
        assert_eq!(dm.exit, 0);
        assert_eq!(reloaded.chat().opened.borrow()[0].pose.as_deref(), Some("thinking"));
    }

    #[test]
    fn request_omits_none_pose_from_json_wire_for_rolling_upgrades() {
        let say_none = Request::Say { room: "#r:x".into(), text: Some("hi".into()), resend: None, pose: None };
        let say_none_json = serde_json::to_string(&say_none).unwrap();
        assert!(!say_none_json.contains("\"pose\""), "{say_none_json}");
        assert_eq!(serde_json::from_str::<Request>(&say_none_json).unwrap(), say_none);

        let dm_none = Request::OpenDirect { user: "@u:x".into(), text: "hi".into(), pose: None };
        let dm_none_json = serde_json::to_string(&dm_none).unwrap();
        assert!(!dm_none_json.contains("\"pose\""), "{dm_none_json}");
        assert_eq!(serde_json::from_str::<Request>(&dm_none_json).unwrap(), dm_none);

        let say_some = Request::Say { room: "#r:x".into(), text: Some("hi".into()), resend: None, pose: Some("happy".into()) };
        let say_some_json = serde_json::to_string(&say_some).unwrap();
        assert!(say_some_json.contains("\"pose\":\"happy\""), "{say_some_json}");
        assert_eq!(serde_json::from_str::<Request>(&say_some_json).unwrap(), say_some);

        let dm_some = Request::OpenDirect { user: "@u:x".into(), text: "hi".into(), pose: Some("thinking".into()) };
        let dm_some_json = serde_json::to_string(&dm_some).unwrap();
        assert!(dm_some_json.contains("\"pose\":\"thinking\""), "{dm_some_json}");
        assert_eq!(serde_json::from_str::<Request>(&dm_some_json).unwrap(), dm_some);
    }

    #[test]
    fn mod_redact_kick_enforces_rooms_protected_users_daily_limit_and_audit_room_say() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_765_800_000_000_u64;
        let mod_cfg = |state_dir: &Path| Config {
            instance: Slug("void".into()),
            state_dir: state_dir.to_path_buf(),
            minds: vec!["@eureka:gamecult.org".into(), "@void:gamecult.org".into()],
            operators: vec!["@meta:gamecult.org".into()],
            own_sender: "@void:gamecult.org".into(),
            daily_cap: Some(10),
            mod_rooms: vec!["#public:gamecult.org".into()],
            mod_audit_room: Some("#operator:gamecult.org".into()),
            protected_users: vec!["@trusted:gamecult.org".into()],
            daily_mod_cap: Some(2),
        };

        let mut engine = Engine::open(mod_cfg(dir.path()), MockChat::new(), t0).unwrap();

        // 1. Input validation (exit 2, zero chat calls).
        for bad in [
            Request::Redact { room: " ".into(), event: "$e1".into(), reason: "spam".into() },
            Request::Redact { room: "#public:gamecult.org".into(), event: "not-event".into(), reason: "spam".into() },
            Request::Redact { room: "#public:gamecult.org".into(), event: "$e1".into(), reason: "   ".into() },
            Request::Redact { room: "#public:gamecult.org".into(), event: "$e1".into(), reason: "a".repeat(501) },
            Request::Kick { room: " ".into(), user: "@spam:x".into(), reason: "spam".into() },
            Request::Kick { room: "#public:gamecult.org".into(), user: "baduser".into(), reason: "spam".into() },
            Request::Kick { room: "#public:gamecult.org".into(), user: "@spam:x".into(), reason: "".into() },
            Request::Kick { room: "#public:gamecult.org".into(), user: "@spam:x".into(), reason: "a".repeat(501) },
        ] {
            let ans = engine.handle(bad, t0 + 100).unwrap();
            assert_eq!(ans.exit, 2, "{ans:?}");
        }

        // 2. RoomNotAllowed (exit 1, zero chat calls).
        let wrong_room_r = engine
            .handle(
                Request::Redact { room: "#private:gamecult.org".into(), event: "$e1".into(), reason: "spam".into() },
                t0 + 200,
            )
            .unwrap();
        assert_eq!(wrong_room_r.exit, 1);
        assert_eq!(wrong_room_r.stdout, "Refused RoomNotAllowed");

        let wrong_room_k = engine
            .handle(
                Request::Kick { room: "#operator:gamecult.org".into(), user: "@spam:x".into(), reason: "spam".into() },
                t0 + 250,
            )
            .unwrap();
        assert_eq!(wrong_room_k.exit, 1);
        assert_eq!(wrong_room_k.stdout, "Refused RoomNotAllowed");

        // 3. ProtectedUser on kick (protected_users, operators, minds, own_sender).
        for protected in ["@trusted:gamecult.org", "@meta:gamecult.org", "@eureka:gamecult.org", "@void:gamecult.org"] {
            let ans = engine
                .handle(
                    Request::Kick { room: "#public:gamecult.org".into(), user: protected.into(), reason: "test".into() },
                    t0 + 300,
                )
                .unwrap();
            assert_eq!(ans.exit, 1, "{protected}: {ans:?}");
            assert_eq!(ans.stdout, "Refused ProtectedUser");
        }

        // 4. Cached room.lines sender enforces ProtectedUser on redact without hitting the mouth;
        //    also records alias mapping !pub -> #public so room IDs resolve cleanly.
        engine
            .record_deliveries(
                &[
                    ChatDelivery {
                        seq: 1,
                        room_alias: "#public:gamecult.org".into(),
                        room_id: "!pub:gamecult.org".into(),
                        event_id: "$prot_ev".into(),
                        sender: "@eureka:gamecult.org".into(),
                        sender_display: "Eureka".into(),
                        text: "hi".into(),
                        at_unix_ms: t0 + 400,
                        context: vec![],
                        mentions: vec![],
                        is_direct: false,
                        image: None,
                        basis: None,
                        form: Form::Message,
                        reply_to: ReplyLink::Absent,
                    },
                    ChatDelivery {
                        seq: 2,
                        room_alias: "#public:gamecult.org".into(),
                        room_id: "!pub:gamecult.org".into(),
                        event_id: "$spam_ev".into(),
                        sender: "@spammer:example.org".into(),
                        sender_display: "Spam".into(),
                        text: "buy stuff".into(),
                        at_unix_ms: t0 + 500,
                        context: vec![],
                        mentions: vec![],
                        is_direct: false,
                        image: None,
                        basis: None,
                        form: Form::Message,
                        reply_to: ReplyLink::Absent,
                    },
                ],
                false,
            )
            .unwrap();

        let prot_redact = engine
            .handle(
                Request::Redact { room: "!pub:gamecult.org".into(), event: "$prot_ev".into(), reason: "oops".into() },
                t0 + 600,
            )
            .unwrap();
        assert_eq!(prot_redact.exit, 1);
        assert_eq!(prot_redact.stdout, "Refused ProtectedUser");
        assert!(engine.chat().redacted.borrow().is_empty());
        assert!(engine.chat().kicked.borrow().is_empty());

        // 5. AlreadyRedacted succeeds (exit 0) and does NOT consume daily_mod_actions.
        engine.chat().redact_replies.borrow_mut().push_back(Ok(ChatRedactReceipt {
            request_id: "x".into(),
            outcome: RedactOutcome::AlreadyRedacted,
            room_id: Some("!pub:gamecult.org".into()),
            event_id: Some("$spam_ev".into()),
            audit_event_id: None,
        }));
        let already = engine
            .handle(
                Request::Redact { room: "!pub:gamecult.org".into(), event: "$spam_ev".into(), reason: " spam ".into() },
                t0 + 700,
            )
            .unwrap();
        assert_eq!(already.exit, 0);
        assert!(already.stdout.contains("AlreadyRedacted"), "{}", already.stdout);
        assert_eq!(engine.chat().redacted.borrow().last().unwrap().reason, "spam");
        assert_eq!(engine.chat().redacted.borrow().last().unwrap().room, "#public:gamecult.org");

        // 6. RedactFailed / KickFailed map to exit 3 (Unavailable); other mouth refusals map to exit 1.
        engine.chat().redact_replies.borrow_mut().push_back(Ok(ChatRedactReceipt {
            request_id: "x".into(),
            outcome: RedactOutcome::RedactFailed,
            room_id: None,
            event_id: None,
            audit_event_id: None,
        }));
        let r_fail = engine
            .handle(
                Request::Redact { room: "#public:gamecult.org".into(), event: "$spam_ev".into(), reason: "spam".into() },
                t0 + 800,
            )
            .unwrap();
        assert_eq!(r_fail.exit, 3);
        assert!(r_fail.stderr.contains("RedactFailed"), "{}", r_fail.stderr);

        engine.chat().kick_replies.borrow_mut().push_back(Ok(ChatKickReceipt {
            request_id: "x".into(),
            outcome: KickOutcome::KickFailed,
            room_id: None,
            audit_event_id: None,
        }));
        let k_fail = engine
            .handle(
                Request::Kick { room: "#public:gamecult.org".into(), user: "@spammer:example.org".into(), reason: "spam".into() },
                t0 + 850,
            )
            .unwrap();
        assert_eq!(k_fail.exit, 3);
        assert!(k_fail.stderr.contains("KickFailed"), "{}", k_fail.stderr);

        // Unobserved event fails closed locally with EventAuthorUnknown (zero mouth calls).
        let r_unknown = engine
            .handle(
                Request::Redact { room: "#public:gamecult.org".into(), event: "$missing".into(), reason: "spam".into() },
                t0 + 900,
            )
            .unwrap();
        assert_eq!(r_unknown.exit, 1);
        assert_eq!(r_unknown.stdout, "Refused EventAuthorUnknown");

        // Observed non-protected event still maps mouth refusal EventNotFound to exit 1.
        engine.chat().redact_replies.borrow_mut().push_back(Ok(ChatRedactReceipt {
            request_id: "x".into(),
            outcome: RedactOutcome::EventNotFound,
            room_id: None,
            event_id: None,
            audit_event_id: None,
        }));
        let r_not_found = engine
            .handle(
                Request::Redact { room: "#public:gamecult.org".into(), event: "$spam_ev".into(), reason: "spam".into() },
                t0 + 905,
            )
            .unwrap();
        assert_eq!(r_not_found.exit, 1);
        assert_eq!(r_not_found.stdout, "Refused EventNotFound");

        // 7. Successful redact (1/2) + kick (2/2) hit daily_mod_cap and persist across reload.
        engine.chat().redact_replies.borrow_mut().push_back(Ok(ChatRedactReceipt {
            request_id: "x".into(),
            outcome: RedactOutcome::Redacted,
            room_id: Some("!pub:gamecult.org".into()),
            event_id: Some("$spam_ev".into()),
            audit_event_id: Some("$audit1".into()),
        }));
        let r_ok = engine
            .handle(
                Request::Redact { room: "#public:gamecult.org".into(), event: "$spam_ev".into(), reason: "spam".into() },
                t0 + 1000,
            )
            .unwrap();
        assert_eq!(r_ok.exit, 0);
        assert!(r_ok.stdout.contains("Redacted") && r_ok.stdout.contains("$audit1"), "{}", r_ok.stdout);

        engine.chat().kick_replies.borrow_mut().push_back(Ok(ChatKickReceipt {
            request_id: "x".into(),
            outcome: KickOutcome::Kicked,
            room_id: Some("!pub:gamecult.org".into()),
            audit_event_id: Some("$audit2".into()),
        }));
        let k_ok = engine
            .handle(
                Request::Kick { room: "#public:gamecult.org".into(), user: "@spammer:example.org".into(), reason: "flooding".into() },
                t0 + 1100,
            )
            .unwrap();
        assert_eq!(k_ok.exit, 0);
        assert!(k_ok.stdout.contains("Kicked") && k_ok.stdout.contains("$audit2"), "{}", k_ok.stdout);

        let st = engine.handle(Request::Status {}, t0 + 1200).unwrap();
        assert!(st.stdout.contains("daily_mod_actions 2/2"), "{}", st.stdout);

        let mut reloaded = Engine::open(mod_cfg(dir.path()), MockChat::new(), t0 + 1300).unwrap();
        let capped_r = reloaded
            .handle(
                Request::Redact { room: "#public:gamecult.org".into(), event: "$spam_ev".into(), reason: "spam".into() },
                t0 + 1300,
            )
            .unwrap();
        assert_eq!(capped_r.exit, 1);
        assert_eq!(capped_r.stdout, "Refused DailyLimit");

        let capped_k = reloaded
            .handle(
                Request::Kick { room: "#public:gamecult.org".into(), user: "@spammer:example.org".into(), reason: "spam".into() },
                t0 + 1350,
            )
            .unwrap();
        assert_eq!(capped_k.exit, 1);
        assert_eq!(capped_k.stdout, "Refused DailyLimit");

        // 8. Say to mod_audit_room (#operator:gamecult.org) bypasses MIND_RUN_BACKSTOP and sends basis: None.
        let room = reloaded.state.rooms.entry("#operator:gamecult.org".into()).or_default();
        for i in 0..MIND_RUN_BACKSTOP {
            room.lines.push(RecordedLine {
                event_id: format!("$op{i}"),
                sender: "@void:gamecult.org".into(),
                at_unix_ms: t0 + 1400 + (i as u64) * 1000,
                local_send: false,
            });
        }
        room.seen_event_id = Some("$op0".into());
        reloaded.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$esc1".into()),
            refusal: None,
            newer: vec![],
        }));
        let audit_say = reloaded
            .handle(
                Request::Say {
                    room: "#operator:gamecult.org".into(),
                    text: Some("Recommend banning @spammer:example.org".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 10_000,
            )
            .unwrap();
        assert_eq!(audit_say.exit, 0, "{audit_say:?}");
        assert_eq!(reloaded.chat().sent.borrow().last().unwrap().basis, None);
    }

    #[test]
    fn host_notice_tail_and_gapped_room_helpers_prevent_spurious_room_moved() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_766_500_000_000_u64;
        let cfg = Config {
            instance: Slug("nibu".into()),
            state_dir: dir.path().to_path_buf(),
            minds: vec!["@nibu:gamecult.org".into()],
            operators: vec!["@meta:gamecult.org".into()],
            own_sender: "@nibu:gamecult.org".into(),
            daily_cap: Some(10),
            mod_rooms: vec![],
            mod_audit_room: None,
            protected_users: vec![],
            daily_mod_cap: None,
        };
        let mut engine = Engine::open(cfg, MockChat::new(), t0).unwrap();

        // 1. record_tail_lines advances seen_event_id without populating client_shown.
        let tail = TailLine {
            room: "#swarm:gamecult.org".into(),
            event_id: "$tail42".into(),
            at_unix_ms: t0 + 1000,
            sender: "@meta:gamecult.org".into(),
            form: Form::Message,
            basis: None,
            body: "latest message".into(),
            reply_to: ReplyLink::Absent,
        };
        engine.record_tail_lines(&[&tail]).unwrap();
        assert!(engine.take_client_shown().is_empty());

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$sent1".into()),
            refusal: None,
            newer: vec![],
        }));
        let ok = engine
            .handle(
                Request::Say {
                    room: "#swarm:gamecult.org".into(),
                    text: Some("Proactive update.".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 2000,
            )
            .unwrap();
        assert_eq!(ok.exit, 0, "{ok:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$tail42".into()),
                since_unix_ms: t0,
            })
        );

        // 2. set_gapped_notice_rooms omits basis only for the named room, and clear restores it.
        engine.set_gapped_notice_rooms(BTreeSet::from(["!dm-gap:gamecult.org".to_string()]));
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$sent2".into()),
            refusal: None,
            newer: vec![],
        }));
        let gapped_say = engine
            .handle(
                Request::Say {
                    room: "!dm-gap:gamecult.org".into(),
                    text: Some("DM reply despite tail gap.".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 3000,
            )
            .unwrap();
        assert_eq!(gapped_say.exit, 0, "{gapped_say:?}");
        assert_eq!(engine.chat().sent.borrow().last().unwrap().basis, None);

        engine.clear_gapped_notice_rooms();
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "x".into(),
            event_id: Some("$sent3".into()),
            refusal: None,
            newer: vec![],
        }));
        let after_clear = engine
            .handle(
                Request::Say {
                    room: "!dm-gap:gamecult.org".into(),
                    text: Some("Follow-up.".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 4000,
            )
            .unwrap();
        assert_eq!(after_clear.exit, 0, "{after_clear:?}");
        assert!(engine.chat().sent.borrow().last().unwrap().basis.is_some());
    }

    #[test]
    fn poll_inbox_empty_outside_turn_and_subagent_cid_guard() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_000_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        let outside = engine.handle(Request::PollInbox { conversation_id: None }, t0).unwrap();
        assert_eq!(outside.exit, 0);
        assert_eq!(outside.stdout, "");

        engine.begin_turn(Some("cid-face".into()), BTreeSet::new(), 0, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![delivery(1, "#swarm:gamecult.org", "$m1", "@meta:x", t0 + 100, "hello")]);
        engine.stage_mid_turn_notices(
            vec![Label("n1".into())],
            vec![],
            BTreeSet::new(),
            "NOTICE-1".into(),
        );
        engine.request_mid_turn_flush();

        // Subagent cid must not drain staged work or consume flush_requested.
        let sub = engine
            .handle(
                Request::PollInbox {
                    conversation_id: Some("cid-sub".into()),
                },
                t0 + 200,
            )
            .unwrap();
        assert_eq!(sub.exit, 0);
        assert_eq!(sub.stdout, "");

        // Missing or empty cid once turn.conversation_id is Some must also fail closed!
        let missing = engine
            .handle(Request::PollInbox { conversation_id: None }, t0 + 210)
            .unwrap();
        assert_eq!(missing.exit, 0);
        assert_eq!(missing.stdout, "");
        let empty = engine
            .handle(
                Request::PollInbox {
                    conversation_id: Some(String::new()),
                },
                t0 + 220,
            )
            .unwrap();
        assert_eq!(empty.exit, 0);
        assert_eq!(empty.stdout, "");

        // Matching cid gets flush first (subagent/missing/empty did NOT consume flush_requested).
        let flush = engine
            .handle(
                Request::PollInbox {
                    conversation_id: Some("cid-face".into()),
                },
                t0 + 300,
            )
            .unwrap();
        assert_eq!(flush.exit, 0);
        assert_eq!(flush.stdout, crate::face_session::MID_TURN_FLUSH_PROMPT);

        // Subsequent PollInbox in the same flushed turn returns empty and leaves staged items unacked.
        let after_flush = engine
            .handle(
                Request::PollInbox {
                    conversation_id: Some("cid-face".into()),
                },
                t0 + 400,
            )
            .unwrap();
        assert_eq!(after_flush.exit, 0);
        assert_eq!(after_flush.stdout, "");
        let flushed_summary = engine.finish_turn();
        assert!(flushed_summary.flush_injected);
        assert!(flushed_summary.had_undelivered_staged);
        assert_eq!(flushed_summary.safe_ack_seq, 0);
        assert!(flushed_summary.delivered_notice_ids.is_empty());

        // Without flush requested, matching cid drains both staged matrix + notices together.
        engine.begin_turn(Some("cid-face".into()), BTreeSet::new(), 0, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![delivery(1, "#swarm:gamecult.org", "$m1", "@meta:x", t0 + 500, "hello")]);
        engine.stage_mid_turn_notices(
            vec![Label("n1".into())],
            vec![],
            BTreeSet::new(),
            "NOTICE-1".into(),
        );
        let drained = engine
            .handle(
                Request::PollInbox {
                    conversation_id: Some("cid-face".into()),
                },
                t0 + 600,
            )
            .unwrap();
        assert_eq!(drained.exit, 0);
        assert!(drained.stdout.contains("hello"), "{}", drained.stdout);
        assert!(drained.stdout.contains("NOTICE-1"), "{}", drained.stdout);
    }

    #[test]
    fn poll_inbox_allows_none_cid_only_before_init_and_fails_closed_after() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_005_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        // Pre-init turn (conversation_id == None) accepts PollInbox { conversation_id: None }.
        engine.begin_turn(None, BTreeSet::new(), 0, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![delivery(1, "#swarm:gamecult.org", "$pre1", "@meta:x", t0 + 50, "pre-init msg")]);
        let pre = engine.handle(Request::PollInbox { conversation_id: None }, t0 + 60).unwrap();
        assert_eq!(pre.exit, 0);
        assert!(pre.stdout.contains("pre-init msg"), "{}", pre.stdout);

        // Once init supplies conversation_id, None must NOT drain staged work or consume flush.
        engine.set_turn_conversation_id("cid-live".into());
        engine.stage_mid_turn_matrix(vec![delivery(2, "#swarm:gamecult.org", "$post2", "@meta:x", t0 + 70, "post-init msg")]);
        engine.request_mid_turn_flush();

        let none_after = engine.handle(Request::PollInbox { conversation_id: None }, t0 + 80).unwrap();
        assert_eq!(none_after.exit, 0);
        assert_eq!(none_after.stdout, "");

        let matched = engine
            .handle(
                Request::PollInbox {
                    conversation_id: Some("cid-live".into()),
                },
                t0 + 90,
            )
            .unwrap();
        assert_eq!(matched.exit, 0);
        assert_eq!(matched.stdout, crate::face_session::MID_TURN_FLUSH_PROMPT);

        let summary = engine.finish_turn();
        assert!(summary.flush_injected);
        assert!(summary.had_undelivered_staged);
        assert_eq!(summary.safe_ack_seq, 1);
    }

    #[test]
    fn poll_inbox_flush_priority_withholds_staged_work() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_010_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-1".into()), BTreeSet::new(), 0, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![delivery(5, "#swarm:gamecult.org", "$m5", "@meta:x", t0 + 100, "staged msg")]);
        engine.stage_mid_turn_notices(vec![Label("n5".into())], vec![], BTreeSet::new(), "staged notice".into());
        engine.request_mid_turn_flush();

        let first = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 200)
            .unwrap();
        assert_eq!(first.stdout, crate::face_session::MID_TURN_FLUSH_PROMPT);

        // Second PreInvocation call after MID_TURN_FLUSH_PROMPT must return empty and leave $m5 / n5 staged and unacked!
        let second = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 250)
            .unwrap();
        assert_eq!(second.exit, 0);
        assert_eq!(second.stdout, "");

        // Subsequent flush request in same turn is ignored (one-shot); finish_turn keeps staged items undelivered.
        engine.request_mid_turn_flush();
        let summary = engine.finish_turn();
        assert!(summary.flush_injected);
        assert!(summary.had_undelivered_staged);
        assert_eq!(summary.safe_ack_seq, 0);
        assert!(summary.handled_matrix_ids.is_empty());
        assert!(summary.delivered_notice_ids.is_empty());
    }

    #[test]
    fn poll_inbox_dedupes_client_shown_and_hides_delivered_from_manual_pending() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_020_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        let m1 = delivery(1, "#swarm:gamecult.org", "$m1", "@meta:x", t0 + 100, "initial");
        let m2 = delivery(2, "#swarm:gamecult.org", "$m2", "@meta:x", t0 + 200, "via pending");
        let m3 = delivery(3, "#swarm:gamecult.org", "$m3", "@meta:x", t0 + 300, "via hook");

        engine.begin_turn(Some("cid-1".into()), BTreeSet::from(["$m1".into()]), 1, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![m2.clone()]);

        // Model calls `mind-chat pending` before PreInvocation -> sees $m2 (not $m1).
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![m1.clone(), m2.clone()],
            tail: None,
            tail_gaps: vec![],
        }));
        let pend1 = engine.handle(Request::Pending { ack: false }, t0 + 250).unwrap();
        assert_eq!(pend1.exit, 0);
        assert!(!pend1.stdout.contains("$m1"), "{}", pend1.stdout);
        assert!(pend1.stdout.contains("$m2"), "{}", pend1.stdout);

        // PreInvocation fires -> $m2 was already in client_shown so it is NOT re-emitted!
        let hook1 = engine.handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 260).unwrap();
        assert_eq!(hook1.stdout, "");

        // Stage $m3, PreInvocation injects $m3, then manual `pending` hides $m1 and $m3.
        engine.stage_mid_turn_matrix(vec![m3.clone()]);
        let hook2 = engine.handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 310).unwrap();
        assert!(hook2.stdout.contains("via hook"), "{}", hook2.stdout);

        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![m1, m2, m3],
            tail: None,
            tail_gaps: vec![],
        }));
        let pend2 = engine.handle(Request::Pending { ack: false }, t0 + 320).unwrap();
        assert!(!pend2.stdout.contains("$m1") && !pend2.stdout.contains("$m3"), "{}", pend2.stdout);

        let summary = engine.finish_turn();
        assert_eq!(summary.safe_ack_seq, 3);
        assert!(!summary.had_undelivered_staged);
    }

    #[test]
    fn active_turn_refuses_client_ack_and_pending_ack() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_030_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-1".into()), BTreeSet::new(), 0, BTreeSet::new());

        let pend_ack = engine.handle(Request::Pending { ack: true }, t0 + 100).unwrap();
        assert_eq!(pend_ack.exit, 1);
        assert_eq!(pend_ack.stdout, "Refused host_owns_ack");

        let direct_ack = engine.handle(Request::Ack { through: 5 }, t0 + 200).unwrap();
        assert_eq!(direct_ack.exit, 1);
        assert_eq!(direct_ack.stdout, "Refused host_owns_ack");

        assert!(engine.chat().acks.borrow().is_empty(), "zero chat.ack calls allowed while turn active");
    }

    #[test]
    fn finish_turn_watermark_caps_safe_ack_seq_below_undelivered_staged() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_040_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-1".into()), BTreeSet::from(["$m10".into()]), 10, BTreeSet::new());
        // Delivered seq 11
        engine.stage_mid_turn_matrix(vec![delivery(11, "#swarm:gamecult.org", "$m11", "@meta:x", t0 + 100, "deliv 11")]);
        let _ = engine.handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 150).unwrap();
        // Non-waking seq 12
        engine.record_mid_turn_non_waking(&[delivery(12, "#swarm:gamecult.org", "$c12", "@eureka:x", t0 + 200, "chat 12")]).unwrap();
        // Undelivered staged seq 13
        engine.stage_mid_turn_matrix(vec![delivery(13, "#swarm:gamecult.org", "$m13", "@meta:x", t0 + 300, "undeliv 13")]);
        // Non-waking seq 14 (after undelivered 13!)
        engine.record_mid_turn_non_waking(&[delivery(14, "#swarm:gamecult.org", "$c14", "@eureka:x", t0 + 400, "chat 14")]).unwrap();

        let summary = engine.finish_turn();
        assert_eq!(summary.safe_ack_seq, 12);
        assert!(summary.had_undelivered_staged);
        assert_eq!(
            summary.handled_matrix_ids,
            vec!["$m10".to_string(), "$m11".to_string(), "$c12".to_string()]
        );
    }

    #[test]
    fn poll_inbox_extends_gapped_notice_rooms_and_write_failure_keeps_staged() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_050_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-1".into()), BTreeSet::new(), 0, BTreeSet::from([Label("n0".into())]));
        engine.set_gapped_notice_rooms(BTreeSet::from(["!dm1:gamecult.org".into()]));

        // Stage mid-turn matrix + notice with tail line + gapped !dm2, then simulate persistence failure on temp file path.
        engine.stage_mid_turn_matrix(vec![delivery(2, "#swarm:gamecult.org", "$m2", "@meta:x", t0 + 100, "persist me")]);
        engine.stage_mid_turn_notices(
            vec![Label("n2".into())],
            vec![TailLine {
                room: "#other:gamecult.org".into(),
                event_id: "$tail2".into(),
                sender: "@peer:x".into(),
                form: Form::Message,
                basis: None,
                body: "tail line".into(),
                reply_to: ReplyLink::Absent,
                at_unix_ms: t0 + 150,
            }],
            BTreeSet::from(["!dm2:gamecult.org".into()]),
            "NOTICE-2".into(),
        );

        let tmp_blocker = engine
            .state_path
            .with_extension(format!("json.tmp.{}", std::process::id()));
        fs::create_dir_all(&tmp_blocker).unwrap();
        let fail_ans = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 200)
            .unwrap();
        assert_eq!(fail_ans.exit, 3);
        fs::remove_dir(&tmp_blocker).unwrap();

        // Neither memory nor disk state advanced seen_event_id after atomic write failure!
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            None
        );
        assert_eq!(
            engine.state.rooms.get("#other:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            None
        );
        let disk_after_fail: GateState =
            serde_json::from_str(&fs::read_to_string(&engine.state_path).unwrap()).unwrap();
        assert_eq!(
            disk_after_fail.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            None
        );
        assert_eq!(
            disk_after_fail.rooms.get("#other:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            None
        );

        // Retry succeeds and still delivers both $m2 and NOTICE-2, advancing both in memory and on disk.
        let ok_ans = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 300)
            .unwrap();
        assert_eq!(ok_ans.exit, 0);
        assert!(ok_ans.stdout.contains("persist me"), "{}", ok_ans.stdout);
        assert!(ok_ans.stdout.contains("NOTICE-2"), "{}", ok_ans.stdout);
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$m2")
        );
        assert_eq!(
            engine.state.rooms.get("#other:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$tail2")
        );

        // Both !dm1 and !dm2 omit SendBasis during the turn.
        for (idx, room) in ["!dm1:gamecult.org", "!dm2:gamecult.org"].iter().enumerate() {
            engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
                request_id: format!("r{idx}"),
                event_id: Some(format!("$s{idx}")),
                refusal: None,
                newer: vec![],
            }));
            let say = engine
                .handle(
                    Request::Say {
                        room: (*room).into(),
                        text: Some("dm reply".into()),
                        resend: None,
                        pose: None,
                    },
                    t0 + 400 + idx as u64,
                )
                .unwrap();
            assert_eq!(say.exit, 0, "{say:?}");
            assert_eq!(engine.chat().sent.borrow().last().unwrap().basis, None);
        }

        // finish_turn clears both !dm1 and !dm2 so subsequent Say restores SendBasis.
        let summary = engine.finish_turn();
        assert_eq!(summary.delivered_notice_ids, vec![Label("n2".into())]);

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r_after".into(),
            event_id: Some("$s_after".into()),
            refusal: None,
            newer: vec![],
        }));
        let after = engine
            .handle(
                Request::Say {
                    room: "!dm1:gamecult.org".into(),
                    text: Some("after turn".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 500,
            )
            .unwrap();
        assert_eq!(after.exit, 0);
        assert!(engine.chat().sent.borrow().last().unwrap().basis.is_some());
    }

    #[test]
    fn poll_inbox_excludes_injected_delivery_rooms_from_gapped_notice_rooms() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_055_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-1".into()), BTreeSet::new(), 0, BTreeSet::new());
        // Pre-existing gap for #swarm:gamecult.org plus a newly staged gap for both #swarm and !dm_only.
        engine.set_gapped_notice_rooms(BTreeSet::from(["#swarm:gamecult.org".into()]));
        engine.stage_mid_turn_matrix(vec![delivery(
            1,
            "#swarm:gamecult.org",
            "$m1",
            "@meta:x",
            t0 + 100,
            "fresh matrix in swarm",
        )]);
        engine.stage_mid_turn_notices(
            vec![Label("n1".into())],
            vec![],
            BTreeSet::from(["!#swarm:gamecult.org:gamecult.org".into(), "!dm_only:gamecult.org".into()]),
            "NOTICE-MIX".into(),
        );

        let ans = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1".into()) }, t0 + 200)
            .unwrap();
        assert_eq!(ans.exit, 0);
        assert!(ans.stdout.contains("fresh matrix in swarm"));
        assert!(ans.stdout.contains("NOTICE-MIX"));

        // Say on #swarm MUST include SendBasis (because seen_event_id just updated to $m1)!
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r1".into(),
            event_id: Some("$s1".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_swarm = engine
            .handle(
                Request::Say {
                    room: "#swarm:gamecult.org".into(),
                    text: Some("reply with basis".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 300,
            )
            .unwrap();
        assert_eq!(say_swarm.exit, 0, "{say_swarm:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$m1".into()),
                since_unix_ms: t0,
            })
        );

        // Say on !dm_only (which received no Matrix delivery) still omits SendBasis.
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r2".into(),
            event_id: Some("$s2".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_dm = engine
            .handle(
                Request::Say {
                    room: "!dm_only:gamecult.org".into(),
                    text: Some("gapped dm".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 400,
            )
            .unwrap();
        assert_eq!(say_dm.exit, 0, "{say_dm:?}");
        assert_eq!(engine.chat().sent.borrow().last().unwrap().basis, None);
    }

    #[test]
    fn poll_inbox_prunes_already_shown_matrix_rooms_from_gapped_notice_rooms() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_060_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        // Case A: #r is staged in gapped_rooms alongside staged $m1; model runs pending(ack=false)
        // before poll_inbox -> poll_inbox sees $m1 in already_shown and MUST NOT gap #r.
        engine.begin_turn(Some("cid-1a".into()), BTreeSet::new(), 0, BTreeSet::new());
        let m1 = delivery(1, "#r:gamecult.org", "$m1", "@meta:x", t0 + 100, "fresh via pending");
        engine.stage_mid_turn_matrix(vec![m1.clone()]);
        engine.stage_mid_turn_notices(
            vec![Label("n1".into())],
            vec![],
            BTreeSet::from(["#r:gamecult.org".into(), "!dm:gamecult.org".into()]),
            "NOTICE-1A".into(),
        );

        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![m1.clone()],
            tail: None,
            tail_gaps: vec![],
        }));
        let pend = engine.handle(Request::Pending { ack: false }, t0 + 150).unwrap();
        assert_eq!(pend.exit, 0);
        assert!(pend.stdout.contains("$m1"), "{}", pend.stdout);

        let poll_a = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1a".into()) }, t0 + 200)
            .unwrap();
        assert_eq!(poll_a.exit, 0);
        assert!(!poll_a.stdout.contains("fresh via pending"), "{}", poll_a.stdout);
        assert!(poll_a.stdout.contains("NOTICE-1A"), "{}", poll_a.stdout);

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r1".into(),
            event_id: Some("$s1".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_r = engine
            .handle(
                Request::Say {
                    room: "#r:gamecult.org".into(),
                    text: Some("reply after already_shown".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 250,
            )
            .unwrap();
        assert_eq!(say_r.exit, 0, "{say_r:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$m1".into()),
                since_unix_ms: t0,
            })
        );

        // !dm had no Matrix delivery or tail, so it still omits SendBasis.
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r2".into(),
            event_id: Some("$s2".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_dm = engine
            .handle(
                Request::Say {
                    room: "!dm:gamecult.org".into(),
                    text: Some("gapped dm".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 300,
            )
            .unwrap();
        assert_eq!(say_dm.exit, 0, "{say_dm:?}");
        assert_eq!(engine.chat().sent.borrow().last().unwrap().basis, None);

        // Case B: early-return poll_inbox (to_inject empty, staged_notices None, already_shown non-empty)
        // must also prune both raw room_id and canonical room name from gapped_notice_rooms.
        let m2 = delivery(2, "#r2:gamecult.org", "$m2", "@meta:x", t0 + 350, "already shown 2");
        engine.stage_mid_turn_matrix(vec![m2.clone()]);
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![m2],
            tail: None,
            tail_gaps: vec![],
        }));
        let pend2 = engine.handle(Request::Pending { ack: false }, t0 + 360).unwrap();
        assert_eq!(pend2.exit, 0);

        engine.set_gapped_notice_rooms(BTreeSet::from([
            "!dm:gamecult.org".into(),
            "#r2:gamecult.org".into(),
        ]));
        engine
            .gapped_notice_rooms
            .insert("!#r2:gamecult.org:gamecult.org".into());
        let poll_b = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1a".into()) }, t0 + 370)
            .unwrap();
        assert_eq!(poll_b.exit, 0);
        assert_eq!(poll_b.stdout, "");
        assert!(engine.gapped_notice_rooms.contains("!dm:gamecult.org"));
        assert!(!engine.gapped_notice_rooms.contains("#r2:gamecult.org"));
        assert!(!engine.gapped_notice_rooms.contains("!#r2:gamecult.org:gamecult.org"));

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r3".into(),
            event_id: Some("$s3".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_r2 = engine
            .handle(
                Request::Say {
                    room: "#r2:gamecult.org".into(),
                    text: Some("reply after early return".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 400,
            )
            .unwrap();
        assert_eq!(say_r2.exit, 0, "{say_r2:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$m2".into()),
                since_unix_ms: t0,
            })
        );
    }

    #[test]
    fn poll_inbox_prunes_merged_and_later_matched_tail_rooms_from_gapped_notice_rooms() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_070_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-1b".into()), BTreeSet::new(), 0, BTreeSet::new());

        // Mid-turn notice poll 1 stages gapped #r (and !dm_only); poll 2 merges matched_tail for #r.
        engine.stage_mid_turn_notices(
            vec![Label("n1".into())],
            vec![],
            BTreeSet::from(["#r:gamecult.org".into(), "!dm_only:gamecult.org".into()]),
            "NOTICE-1".into(),
        );
        engine.stage_mid_turn_notices(
            vec![Label("n2".into())],
            vec![TailLine {
                room: "#r:gamecult.org".into(),
                event_id: "$tail1".into(),
                sender: "@peer:x".into(),
                form: Form::Message,
                basis: None,
                body: "tail caught up".into(),
                reply_to: ReplyLink::Absent,
                at_unix_ms: t0 + 100,
            }],
            BTreeSet::new(),
            "NOTICE-2".into(),
        );

        let poll1 = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1b".into()) }, t0 + 200)
            .unwrap();
        assert_eq!(poll1.exit, 0);
        assert!(poll1.stdout.contains("NOTICE-1") && poll1.stdout.contains("NOTICE-2"), "{}", poll1.stdout);
        assert_eq!(
            engine.state.rooms.get("#r:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$tail1")
        );
        assert!(!engine.gapped_notice_rooms.contains("#r:gamecult.org"));
        assert!(engine.gapped_notice_rooms.contains("!dm_only:gamecult.org"));

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r1".into(),
            event_id: Some("$s1".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_r = engine
            .handle(
                Request::Say {
                    room: "#r:gamecult.org".into(),
                    text: Some("reply with tail basis".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 250,
            )
            .unwrap();
        assert_eq!(say_r.exit, 0, "{say_r:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$tail1".into()),
                since_unix_ms: t0,
            })
        );

        // Even if !dm_only was already in gapped_notice_rooms from poll1, a later notice poll
        // bringing matched_tail for !dm_only keeps gapped_notice_rooms intact on write failure,
        // then prunes !dm_only once persistence succeeds.
        engine.stage_mid_turn_notices(
            vec![Label("n3".into())],
            vec![TailLine {
                room: "!dm_only:gamecult.org".into(),
                event_id: "$tail_dm".into(),
                sender: "@peer:x".into(),
                form: Form::Message,
                basis: None,
                body: "dm caught up".into(),
                reply_to: ReplyLink::Absent,
                at_unix_ms: t0 + 300,
            }],
            BTreeSet::new(),
            "NOTICE-3".into(),
        );
        let tmp_blocker = engine
            .state_path
            .with_extension(format!("json.tmp.{}", std::process::id()));
        fs::create_dir_all(&tmp_blocker).unwrap();
        let fail_poll = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1b".into()) }, t0 + 350)
            .unwrap();
        assert_eq!(fail_poll.exit, 3);
        fs::remove_dir(&tmp_blocker).unwrap();
        assert!(engine.gapped_notice_rooms.contains("!dm_only:gamecult.org"));

        let ok_poll = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-1b".into()) }, t0 + 400)
            .unwrap();
        assert_eq!(ok_poll.exit, 0);
        assert!(!engine.gapped_notice_rooms.contains("!dm_only:gamecult.org"));

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r2".into(),
            event_id: Some("$s2".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_dm = engine
            .handle(
                Request::Say {
                    room: "!dm_only:gamecult.org".into(),
                    text: Some("dm with tail basis".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 450,
            )
            .unwrap();
        assert_eq!(say_dm.exit, 0, "{say_dm:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$tail_dm".into()),
                since_unix_ms: t0,
            })
        );
    }

    #[test]
    fn manual_tail_and_pending_prune_gapped_notice_rooms_when_seen_advances() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_080_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-1c".into()), BTreeSet::new(), 0, BTreeSet::new());
        engine.set_gapped_notice_rooms(BTreeSet::from([
            "#r:gamecult.org".into(),
            "!#r_alias:gamecult.org:gamecult.org".into(),
        ]));

        // Model runs `tail --room #r` advancing seen_event_id -> say --room #r sends Some(SendBasis).
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![],
            tail: Some(vec![TailLine {
                room: "#r:gamecult.org".into(),
                event_id: "$t1".into(),
                sender: "@meta:x".into(),
                form: Form::Message,
                basis: None,
                body: "seen via tail".into(),
                reply_to: ReplyLink::Absent,
                at_unix_ms: t0 + 100,
            }]),
            tail_gaps: vec![],
        }));
        let tail_ans = engine
            .handle(Request::Tail { room: Some("#r:gamecult.org".into()) }, t0 + 150)
            .unwrap();
        assert_eq!(tail_ans.exit, 0);
        assert!(!engine.gapped_notice_rooms.contains("#r:gamecult.org"));

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r1".into(),
            event_id: Some("$s1".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_r = engine
            .handle(
                Request::Say {
                    room: "#r:gamecult.org".into(),
                    text: Some("reply after tail".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 200,
            )
            .unwrap();
        assert_eq!(say_r.exit, 0, "{say_r:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$t1".into()),
                since_unix_ms: t0,
            })
        );

        // Model runs `pending(ack=false)` for #r_alias when stale raw room_id was in gapped_notice_rooms:
        // state.aliases learns !#r_alias -> #r_alias and both raw + canonical are pruned.
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![delivery(
                1,
                "#r_alias:gamecult.org",
                "$p1",
                "@meta:x",
                t0 + 250,
                "seen via pending",
            )],
            tail: None,
            tail_gaps: vec![],
        }));
        let pend_ans = engine.handle(Request::Pending { ack: false }, t0 + 300).unwrap();
        assert_eq!(pend_ans.exit, 0);
        assert!(!engine.gapped_notice_rooms.contains("!#r_alias:gamecult.org:gamecult.org"));
        assert!(!engine.gapped_notice_rooms.contains("#r_alias:gamecult.org"));

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r2".into(),
            event_id: Some("$s2".into()),
            refusal: None,
            newer: vec![],
        }));
        let say_alias = engine
            .handle(
                Request::Say {
                    room: "#r_alias:gamecult.org".into(),
                    text: Some("reply after pending".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 350,
            )
            .unwrap();
        assert_eq!(say_alias.exit, 0, "{say_alias:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$p1".into()),
                since_unix_ms: t0,
            })
        );
    }

    #[test]
    fn request_poll_inbox_omits_none_cid_and_rejects_unknown_fields() {
        let none_json = serde_json::to_string(&Request::PollInbox { conversation_id: None }).unwrap();
        assert_eq!(none_json, r#"{"op":"poll_inbox"}"#);

        let some_json = serde_json::to_string(&Request::PollInbox {
            conversation_id: Some("abc-123".into()),
        })
        .unwrap();
        assert_eq!(some_json, r#"{"op":"poll_inbox","conversation_id":"abc-123"}"#);

        assert!(serde_json::from_str::<Request>(r#"{"op":"poll_inbox","extra":1}"#).is_err());
    }

    #[test]
    fn record_line_one_shot_local_send_reconciliation() {
        let t0 = 1_767_000_000_000_u64;

        // (a) local_send=true $ev at t=1000 followed by ctx:1139 snaps to 1139 (local_send=false) and stays 1 line,
        //     and a repeat ctx:1139 stays 1 line.
        let mut room_a = RoomState::default();
        record_line(
            &mut room_a,
            RecordedLine {
                event_id: "$ev1".into(),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_000,
                local_send: true,
            },
            false,
        );
        record_line(
            &mut room_a,
            RecordedLine {
                event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 1_139),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_139,
                local_send: false,
            },
            true,
        );
        assert_eq!(room_a.lines.len(), 1);

        // Exact-ms ctx: match also clears local_send=false so a later ctx: within skew stays distinct.
        let mut room_exact = RoomState::default();
        record_line(
            &mut room_exact,
            RecordedLine {
                event_id: "$exact1".into(),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_000,
                local_send: true,
            },
            false,
        );
        record_line(
            &mut room_exact,
            RecordedLine {
                event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 1_000),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_000,
                local_send: false,
            },
            true,
        );
        assert_eq!(room_exact.lines.len(), 1);
        assert!(!room_exact.lines[0].local_send);
        record_line(
            &mut room_exact,
            RecordedLine {
                event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 1_150),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_150,
                local_send: false,
            },
            true,
        );
        assert_eq!(room_exact.lines.len(), 2);
        assert_eq!(room_a.lines[0].event_id, "$ev1");
        assert_eq!(room_a.lines[0].at_unix_ms, t0 + 1_139);
        assert!(!room_a.lines[0].local_send);

        record_line(
            &mut room_a,
            RecordedLine {
                event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 1_139),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_139,
                local_send: false,
            },
            true,
        );
        assert_eq!(room_a.lines.len(), 1);

        // Exact-ms ctx: match also clears local_send=false so a later ctx: within skew stays distinct.
        let mut room_exact = RoomState::default();
        record_line(
            &mut room_exact,
            RecordedLine {
                event_id: "$exact1".into(),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_000,
                local_send: true,
            },
            false,
        );
        record_line(
            &mut room_exact,
            RecordedLine {
                event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 1_000),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_000,
                local_send: false,
            },
            true,
        );
        assert_eq!(room_exact.lines.len(), 1);
        assert!(!room_exact.lines[0].local_send);
        record_line(
            &mut room_exact,
            RecordedLine {
                event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 1_150),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 1_150,
                local_send: false,
            },
            true,
        );
        assert_eq!(room_exact.lines.len(), 2);

        // (b) Rapid double local_send (t=0, t=2000) followed by ctx:130 and ctx:2130 reconciles 1-to-1 and keeps BOTH lines.
        let mut room_b = RoomState::default();
        record_line(
            &mut room_b,
            RecordedLine { event_id: "$r1".into(), sender: "@nibu:gamecult.org".into(), at_unix_ms: t0, local_send: true },
            false,
        );
        record_line(
            &mut room_b,
            RecordedLine { event_id: "$r2".into(), sender: "@nibu:gamecult.org".into(), at_unix_ms: t0 + 2_000, local_send: true },
            false,
        );
        record_line(
            &mut room_b,
            RecordedLine { event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 130), sender: "@nibu:gamecult.org".into(), at_unix_ms: t0 + 130, local_send: false },
            true,
        );
        record_line(
            &mut room_b,
            RecordedLine { event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + 2_130), sender: "@nibu:gamecult.org".into(), at_unix_ms: t0 + 2_130, local_send: false },
            true,
        );
        assert_eq!(room_b.lines.len(), 2);
        assert_eq!(room_b.lines[0].event_id, "$r1");
        assert_eq!(room_b.lines[0].at_unix_ms, t0 + 130);
        assert!(!room_b.lines[0].local_send);
        assert_eq!(room_b.lines[1].event_id, "$r2");
        assert_eq!(room_b.lines[1].at_unix_ms, t0 + 2_130);
        assert!(!room_b.lines[1].local_send);

        // (c) 3 rapid ctx: Mind lines (t=0, 1500, 3000) + real $ev4 (t=4500, local_send=false) keeps ALL 4 lines (does NOT bypass MIND_RUN_BACKSTOP).
        let mut room_c = RoomState::default();
        for (idx, offset) in [0_u64, 1_500, 3_000].into_iter().enumerate() {
            record_line(
                &mut room_c,
                RecordedLine {
                    event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + offset),
                    sender: "@nibu:gamecult.org".into(),
                    at_unix_ms: t0 + offset,
                    local_send: false,
                },
                true,
            );
            assert_eq!(room_c.lines.len(), idx + 1);
        }
        record_line(
            &mut room_c,
            RecordedLine {
                event_id: "$ev4".into(),
                sender: "@nibu:gamecult.org".into(),
                at_unix_ms: t0 + 4_500,
                local_send: false,
            },
            false,
        );
        assert_eq!(room_c.lines.len(), 4);
        assert_eq!(
            trailing_mind_run(&room_c, "#aetheria:gamecult.org", "@nibu:gamecult.org", &["@nibu:gamecult.org".into()], t0 + 5_000),
            4
        );

        // (d) Human $h1 (t=0, local_send=false) + 3 Mind ctx: + human ctx:2000 keeps the human break (does NOT trigger MIND_RUN_BACKSTOP).
        let mut room_d = RoomState::default();
        record_line(
            &mut room_d,
            RecordedLine { event_id: "$h1".into(), sender: "@meta:gamecult.org".into(), at_unix_ms: t0, local_send: false },
            false,
        );
        for offset in [500_u64, 1_000, 1_500] {
            record_line(
                &mut room_d,
                RecordedLine {
                    event_id: format!("ctx:{}:@nibu:gamecult.org", t0 + offset),
                    sender: "@nibu:gamecult.org".into(),
                    at_unix_ms: t0 + offset,
                    local_send: false,
                },
                true,
            );
        }
        record_line(
            &mut room_d,
            RecordedLine {
                event_id: format!("ctx:{}:@meta:gamecult.org", t0 + 2_000),
                sender: "@meta:gamecult.org".into(),
                at_unix_ms: t0 + 2_000,
                local_send: false,
            },
            true,
        );
        assert_eq!(room_d.lines.len(), 5);
        assert_eq!(
            trailing_mind_run(&room_d, "#aetheria:gamecult.org", "@nibu:gamecult.org", &["@nibu:gamecult.org".into()], t0 + 3_000),
            0
        );
    }

    #[test]
    fn minds_coordination_room_exempts_backstop_but_keeps_daily_cap() {
        assert!(is_minds_coordination_room("#minds:gamecult.org"));
        assert!(is_minds_coordination_room("#Minds:gamecult.org"));
        assert!(is_minds_coordination_room("#minds"));
        assert!(!is_minds_coordination_room("#minds-extra:gamecult.org"));
        assert!(!is_minds_coordination_room("!minds:gamecult.org"));
        assert!(!is_minds_coordination_room("#general:gamecult.org"));
        assert!(!is_minds_coordination_room("#aetheria:gamecult.org"));

        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_100_000_000_u64;
        // Daily cap = MIND_RUN_BACKSTOP + 2 so (MIND_RUN_BACKSTOP + 1) says in #minds (+ alias) succeed, then next hits daily_cap.
        let cap = (MIND_RUN_BACKSTOP + 2) as u32;
        let mut engine = Engine::open(cfg(dir.path(), Some(cap)), MockChat::new(), t0).unwrap();

        // 1. pending in #minds (and via room_id alias -> #minds) with MIND_RUN_BACKSTOP+ consecutive Mind lines does NOT report MIND_RUN_BACKSTOP.
        let mut d_minds = delivery(1, "#minds:gamecult.org", "$mm_top", "@eureka:gamecult.org", t0 + 25_000, "mind line past backstop");
        d_minds.room_id = "!minds_id:gamecult.org".into();
        d_minds.context = (1..=MIND_RUN_BACKSTOP as u64)
            .map(|i| ContextLine {
                sender: "@eureka:gamecult.org".into(),
                text: format!("ctx {i}"),
                at_unix_ms: t0 + i * 1_000,
            })
            .collect();
        engine.chat().pending_replies.borrow_mut().push_back(Ok(ChatPending {
            persona: "nibu".into(),
            deliveries: vec![d_minds],
            tail: None,
            tail_gaps: vec![],
        }));
        let pend_minds = engine.handle(Request::Pending { ack: false }, t0 + 26_000).unwrap();
        assert_eq!(pend_minds.exit, 0);
        assert!(!pend_minds.stdout.contains("MIND_RUN_BACKSTOP"), "{}", pend_minds.stdout);

        // 2. MIND_RUN_BACKSTOP consecutive Mind lines in #aetheria, #general, and #minds-extra STILL refuse next say with mind_run_backstop.
        for (room_idx, room_name) in ["#aetheria:gamecult.org", "#general:gamecult.org", "#minds-extra:gamecult.org"].into_iter().enumerate() {
            let base = ((room_idx as u64) + 1) * 100;
            let lines = (1..=MIND_RUN_BACKSTOP as u64)
                .map(|i| delivery(base + i, room_name, &format!("$r{room_idx}-{i}"), "@eureka:gamecult.org", t0 + 30_000 + i * 1_000, "mind line"))
                .collect::<Vec<_>>();
            engine.record_deliveries(&lines, true).unwrap();
            let refused = engine
                .handle(
                    Request::Say {
                        room: room_name.into(),
                        text: Some("mind line past backstop".into()),
                        resend: None,
                        pose: None,
                    },
                    t0 + 60_000,
                )
                .unwrap();
            assert_eq!(refused.exit, 1, "{room_name}: {refused:?}");
            assert!(refused.stdout.contains("Refused mind_run_backstop"), "{room_name}: {}", refused.stdout);
        }

        // 3. (MIND_RUN_BACKSTOP + 1) consecutive says in #minds:gamecult.org + 1 say via !minds_id:gamecult.org (resolved via state.aliases) all succeed,
        //    then next hits daily_cap.
        for i in 1..=(MIND_RUN_BACKSTOP as u64 + 1) {
            engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
                request_id: format!("req-{i}"),
                event_id: Some(format!("$ms{i}")),
                refusal: None,
                newer: vec![],
            }));
            let ok = engine
                .handle(
                    Request::Say {
                        room: "#minds:gamecult.org".into(),
                        text: Some(format!("coord {i}")),
                        resend: None,
                        pose: None,
                    },
                    t0 + 70_000 + i * 1_000,
                )
                .unwrap();
            assert_eq!(ok.exit, 0, "say #{i} failed: {ok:?}");
            assert!(engine.chat().sent.borrow().last().unwrap().basis.is_some());
        }
        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "req-alias".into(),
            event_id: Some("$ms_alias".into()),
            refusal: None,
            newer: vec![],
        }));
        let alias_ok = engine
            .handle(
                Request::Say {
                    room: "!minds_id:gamecult.org".into(),
                    text: Some("coord via room id".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 100_000,
            )
            .unwrap();
        assert_eq!(alias_ok.exit, 0, "alias say failed: {alias_ok:?}");

        let capped = engine
            .handle(
                Request::Say {
                    room: "#minds:gamecult.org".into(),
                    text: Some("hits daily cap".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 101_000,
            )
            .unwrap();
        assert_eq!(capped.exit, 1);
        assert!(capped.stdout.contains("Refused daily_cap"), "{}", capped.stdout);
    }

    #[test]
    fn poll_inbox_human_message_immediately_resets_mind_run_backstop() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_150_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        // MIND_RUN_BACKSTOP consecutive Mind lines in #aetheria:gamecult.org -> say refuses with mind_run_backstop.
        let prior: Vec<ChatDelivery> = (1..=MIND_RUN_BACKSTOP as u64)
            .map(|i| delivery(i, "#aetheria:gamecult.org", &format!("$m{i}"), "@eureka:gamecult.org", t0 + i * 1_000, "mind"))
            .collect();
        engine.record_deliveries(&prior, true).unwrap();
        let refused = engine
            .handle(
                Request::Say {
                    room: "#aetheria:gamecult.org".into(),
                    text: Some("blocked".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 25_000,
            )
            .unwrap();
        assert_eq!(refused.exit, 1);
        assert!(refused.stdout.contains("Refused mind_run_backstop"), "{}", refused.stdout);

        // Mid-turn human message arrives via PollInbox -> immediately updates room.lines + seen_event_id and unblocks say!
        engine.begin_turn(Some("cid-reset".into()), BTreeSet::new(), 0, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![delivery(
            MIND_RUN_BACKSTOP as u64 + 1,
            "#aetheria:gamecult.org",
            "$human1",
            "@meta:gamecult.org",
            t0 + 26_000,
            "hey nibu",
        )]);
        let injected = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-reset".into()) }, t0 + 26_500)
            .unwrap();
        assert_eq!(injected.exit, 0);
        assert!(injected.stdout.contains("hey nibu"), "{}", injected.stdout);
        assert_eq!(
            engine.state.rooms.get("#aetheria:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$human1")
        );

        engine.chat().send_replies.borrow_mut().push_back(Ok(ChatSendReceipt {
            request_id: "r-ok".into(),
            event_id: Some("$reply1".into()),
            refusal: None,
            newer: vec![],
        }));
        let allowed = engine
            .handle(
                Request::Say {
                    room: "#aetheria:gamecult.org".into(),
                    text: Some("on it!".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 27_000,
            )
            .unwrap();
        assert_eq!(allowed.exit, 0, "{allowed:?}");
        assert_eq!(
            engine.chat().sent.borrow().last().unwrap().basis,
            Some(SendBasis {
                seen_event_id: Some("$human1".into()),
                since_unix_ms: t0,
            })
        );
    }

    #[test]
    fn host_owns_ack_refuses_ack_and_pending_ack_even_between_turns() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_200_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        // Standalone default (host_owns_ack == false) still permits ack outside a turn.
        let allowed = engine.handle(Request::Ack { through: 2 }, t0 + 100).unwrap();
        assert_eq!(allowed.exit, 0);
        assert_eq!(*engine.chat().acks.borrow(), vec![2]);

        // Once daemon enables host_owns_ack, ack and pending --ack are ALWAYS refused
        // even with turn_inbox == None.
        engine.set_host_owns_ack(true);
        let pend_ack = engine.handle(Request::Pending { ack: true }, t0 + 200).unwrap();
        assert_eq!(pend_ack.exit, 1);
        assert_eq!(pend_ack.stdout, "Refused host_owns_ack");

        let direct_ack = engine.handle(Request::Ack { through: 5 }, t0 + 300).unwrap();
        assert_eq!(direct_ack.exit, 1);
        assert_eq!(direct_ack.stdout, "Refused host_owns_ack");
        assert_eq!(*engine.chat().acks.borrow(), vec![2], "no mouth ack calls after host_owns_ack");
    }

    #[test]
    fn redact_fails_closed_when_evicted_and_remembers_protected_authors_past_room_lines_cap() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_210_000_000_u64;
        let mod_cfg = Config {
            instance: Slug("void".into()),
            state_dir: dir.path().to_path_buf(),
            minds: vec!["@eureka:gamecult.org".into(), "@void:gamecult.org".into()],
            operators: vec!["@meta:gamecult.org".into()],
            own_sender: "@void:gamecult.org".into(),
            daily_cap: Some(10),
            mod_rooms: vec!["#public:gamecult.org".into()],
            mod_audit_room: Some("#operator:gamecult.org".into()),
            protected_users: vec!["@trusted:gamecult.org".into()],
            daily_mod_cap: Some(10),
        };
        let mut engine = Engine::open(mod_cfg, MockChat::new(), t0).unwrap();

        // Record a protected message and a non-protected spam message, then push 40 more messages
        // so both are evicted from room.lines (cap 32) but retained in event_authors (cap 512).
        let mut batch = vec![
            delivery(1, "#public:gamecult.org", "$prot_old", "@trusted:gamecult.org", t0 + 1, "protected"),
            delivery(2, "#public:gamecult.org", "$spam_old", "@spammer:example.org", t0 + 2, "spam"),
        ];
        for i in 3..=42_u64 {
            batch.push(delivery(
                i,
                "#public:gamecult.org",
                &format!("$filler{i}"),
                "@guest:example.org",
                t0 + i,
                "filler",
            ));
        }
        engine.record_deliveries(&batch, false).unwrap();
        assert!(
            !engine.state.rooms["#public:gamecult.org"]
                .lines
                .iter()
                .any(|l| l.event_id == "$prot_old"),
            "test setup: $prot_old must be evicted from room.lines"
        );

        let prot_refused = engine
            .handle(
                Request::Redact {
                    room: "#public:gamecult.org".into(),
                    event: "$prot_old".into(),
                    reason: "oops".into(),
                },
                t0 + 100,
            )
            .unwrap();
        assert_eq!(prot_refused.exit, 1);
        assert_eq!(prot_refused.stdout, "Refused ProtectedUser");
        assert!(engine.chat().redacted.borrow().is_empty());

        // Non-protected event still remembered in event_authors is allowed.
        engine.chat().redact_replies.borrow_mut().push_back(Ok(ChatRedactReceipt {
            request_id: "x".into(),
            outcome: RedactOutcome::Redacted,
            room_id: Some("!pub:gamecult.org".into()),
            event_id: Some("$spam_old".into()),
            audit_event_id: Some("$a1".into()),
        }));
        let spam_ok = engine
            .handle(
                Request::Redact {
                    room: "#public:gamecult.org".into(),
                    event: "$spam_old".into(),
                    reason: "spam".into(),
                },
                t0 + 101,
            )
            .unwrap();
        assert_eq!(spam_ok.exit, 0);

        // Push EVENT_AUTHORS_CAP + 5 more messages so $prot_old is evicted from event_authors too -> fail closed!
        let overflow: Vec<ChatDelivery> = (100..(100 + EVENT_AUTHORS_CAP as u64 + 5))
            .map(|i| {
                delivery(
                    i,
                    "#public:gamecult.org",
                    &format!("$ov{i}"),
                    "@guest:example.org",
                    t0 + i,
                    "x",
                )
            })
            .collect();
        engine.record_deliveries(&overflow, false).unwrap();
        let evicted = engine
            .handle(
                Request::Redact {
                    room: "#public:gamecult.org".into(),
                    event: "$prot_old".into(),
                    reason: "oops".into(),
                },
                t0 + 1000,
            )
            .unwrap();
        assert_eq!(evicted.exit, 1);
        assert_eq!(evicted.stdout, "Refused EventAuthorUnknown");
        assert_eq!(engine.chat().redacted.borrow().len(), 1, "evicted event must not hit mouth");
    }

    #[test]
    fn poll_inbox_caps_json_under_max_line_bytes_and_leaves_overflow_staged() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_220_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-cap".into()), BTreeSet::new(), 0, BTreeSet::new());
        let big_body = "x".repeat(600_000);
        engine.stage_mid_turn_matrix(vec![
            delivery(1, "#swarm:gamecult.org", "$big1", "@meta:x", t0 + 100, &big_body),
            delivery(2, "#swarm:gamecult.org", "$big2", "@meta:x", t0 + 200, &big_body),
        ]);
        engine.stage_mid_turn_notices(
            vec![Label("n-big".into())],
            vec![],
            BTreeSet::new(),
            "NOTICE-AFTER-BIG".into(),
        );

        // First poll delivers only $big1 under MAX_LINE_BYTES, leaving $big2 and notice staged.
        let p1 = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-cap".into()) }, t0 + 300)
            .unwrap();
        assert_eq!(p1.exit, 0);
        let j1 = serde_json::to_string(&p1).unwrap();
        assert!(j1.len() < MAX_LINE_BYTES as usize, "len={}", j1.len());
        assert!(p1.stdout.contains("$big1"));
        assert!(!p1.stdout.contains("$big2"));
        assert!(!p1.stdout.contains("NOTICE-AFTER-BIG"));

        // Second poll delivers $big2 + NOTICE-AFTER-BIG cleanly under MAX_LINE_BYTES.
        let p2 = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-cap".into()) }, t0 + 400)
            .unwrap();
        assert_eq!(p2.exit, 0);
        let j2 = serde_json::to_string(&p2).unwrap();
        assert!(j2.len() < MAX_LINE_BYTES as usize, "len={}", j2.len());
        assert!(p2.stdout.contains("$big2"));
        assert!(p2.stdout.contains("NOTICE-AFTER-BIG"));

        // Single oversized delivery (> MAX_LINE_BYTES) truncates cleanly instead of wedging.
        let huge_body = "z".repeat(1_200_000);
        engine.stage_mid_turn_matrix(vec![delivery(
            3,
            "#swarm:gamecult.org",
            "$huge3",
            "@meta:x",
            t0 + 500,
            &huge_body,
        )]);
        let p3 = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-cap".into()) }, t0 + 600)
            .unwrap();
        let j3 = serde_json::to_string(&p3).unwrap();
        assert!(j3.len() < MAX_LINE_BYTES as usize, "len={}", j3.len());
        assert!(p3.stdout.contains("[truncated by gate size limit]"));

        // Single oversized notice (> MAX_LINE_BYTES) also truncates cleanly while preserving END marker.
        let huge_notice = format!(
            "<<<SELF_TO_FACE_NOTICES_BEGIN>>>\n{}\n<<<SELF_TO_FACE_NOTICES_END>>>\n",
            "n".repeat(1_200_000)
        );
        engine.stage_mid_turn_notices(
            vec![Label("n-huge".into())],
            vec![],
            BTreeSet::new(),
            huge_notice,
        );
        let p4 = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-cap".into()) }, t0 + 700)
            .unwrap();
        let j4 = serde_json::to_string(&p4).unwrap();
        assert!(j4.len() < MAX_LINE_BYTES as usize, "len={}", j4.len());
        assert!(p4.stdout.contains("[truncated by gate size limit]"));
        assert!(p4.stdout.contains("<<<SELF_TO_FACE_NOTICES_END>>>"));

        // Single delivery whose non-body metadata (context/reply_to/sender_display) alone exceeds
        // MAX_LINE_BYTES must emit a non-empty truncated delivery/placeholder instead of "".
        let mut meta_huge = delivery(4, "#swarm:gamecult.org", "$meta4", "@meta:x", t0 + 800, "small body");
        meta_huge.sender_display = "D".repeat(200_000);
        meta_huge.context = vec![ContextLine {
            sender: "@ctx:x".into(),
            text: "c".repeat(1_100_000),
            at_unix_ms: t0 + 799,
        }];
        engine.stage_mid_turn_matrix(vec![meta_huge]);
        let p5 = engine
            .handle(Request::PollInbox { conversation_id: Some("cid-cap".into()) }, t0 + 900)
            .unwrap();
        let j5 = serde_json::to_string(&p5).unwrap();
        assert!(j5.len() < MAX_LINE_BYTES as usize, "len={}", j5.len());
        assert!(!p5.stdout.is_empty(), "oversized metadata delivery must not silently drop to empty");
        assert!(p5.stdout.contains("small body") || p5.stdout.contains("truncated by gate size limit"), "{}", p5.stdout);
    }

    #[cfg(unix)]
    #[test]
    fn poll_inbox_does_not_commit_or_drain_when_socket_write_fails() {
        use std::os::unix::net::UnixStream;

        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_230_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        engine.begin_turn(Some("cid-sock".into()), BTreeSet::new(), 0, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![delivery(
            1,
            "#swarm:gamecult.org",
            "$sock1",
            "@meta:x",
            t0 + 100,
            "do not lose me",
        )]);
        engine.stage_mid_turn_notices(
            vec![Label("n-sock".into())],
            vec![],
            BTreeSet::new(),
            "NOTICE-KEEP".into(),
        );

        let (reader, mut writer) = UnixStream::pair().unwrap();
        drop(reader);
        assert!(
            !socket::write_and_commit_poll_inbox(&mut engine, &mut writer, Some("cid-sock".into())),
            "writing to a closed peer must fail"
        );
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            None
        );

        // Next successful socket write still delivers both $sock1 and NOTICE-KEEP.
        let (mut ok_reader, mut ok_writer) = UnixStream::pair().unwrap();
        assert!(socket::write_and_commit_poll_inbox(
            &mut engine,
            &mut ok_writer,
            Some("cid-sock".into())
        ));
        drop(ok_writer);
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut ok_reader, &mut buf).unwrap();
        let ans: Answer = serde_json::from_str(&buf).unwrap();
        assert!(ans.stdout.contains("do not lose me"));
        assert!(ans.stdout.contains("NOTICE-KEEP"));
        assert_eq!(
            engine.state.rooms.get("#swarm:gamecult.org").and_then(|r| r.seen_event_id.as_deref()),
            Some("$sock1")
        );
    }

    #[cfg(unix)]
    #[test]
    fn poll_inbox_and_status_stay_responsive_while_rudp_io_blocks() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        struct BlockingChat {
            entered_tx: Mutex<Option<mpsc::Sender<()>>>,
            release_rx: Mutex<mpsc::Receiver<()>>,
        }

        impl Chat for BlockingChat {
            fn pending(&self, after_seq: u64) -> Result<ChatPending> {
                if after_seq == 0 {
                    if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let _ = self.release_rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
                }
                Ok(ChatPending {
                    persona: "nibu".into(),
                    deliveries: vec![],
                    tail: None,
                    tail_gaps: vec![],
                })
            }
            fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
                if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = self.release_rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Ok(ChatSendReceipt {
                    request_id: request.request_id.clone(),
                    event_id: Some("$sent-blocked".into()),
                    refusal: None,
                    newer: vec![],
                })
            }
            fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
                anyhow::bail!("unused")
            }
            fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
                anyhow::bail!("unused")
            }
            fn redact(&self, _: &ChatRedactRequest) -> Result<ChatRedactReceipt> {
                anyhow::bail!("unused")
            }
            fn kick(&self, _: &ChatKickRequest) -> Result<ChatKickReceipt> {
                anyhow::bail!("unused")
            }
            fn ack(&self, _: u64) -> Result<()> {
                Ok(())
            }
            fn read(&self, _: &ChatRead) -> Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("gate.sock");
        let t0 = 1_767_240_000_000_u64;

        // Part A: host `fetch_pending_shared` blocks inside RUDP -> `PollInbox` over Unix socket responds immediately.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let chat = BlockingChat {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(release_rx),
        };
        let engine = Arc::new(Mutex::new(Engine::open(cfg(dir.path(), Some(10)), chat, t0).unwrap()));
        {
            let mut g = engine.lock().unwrap();
            g.begin_turn(Some("cid-fast".into()), BTreeSet::new(), 0, BTreeSet::new());
            g.stage_mid_turn_matrix(vec![delivery(
                1,
                "#swarm:gamecult.org",
                "$fast1",
                "@meta:x",
                t0 + 100,
                "urgent mid-turn msg",
            )]);
        }

        let listener = bind_gate(&sock).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let eng_srv = Arc::clone(&engine);
        let srv_handle = std::thread::spawn(move || serve_bound(listener, &eng_srv, &stop_srv, || t0));

        let eng_poll = Arc::clone(&engine);
        let fetch_handle = std::thread::spawn(move || fetch_pending_shared(&eng_poll));
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("fetch_pending did not enter Chat::pending");

        let started = Instant::now();
        let poll_ans = call_socket(
            &sock,
            &Request::PollInbox { conversation_id: Some("cid-fast".into()) },
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "PollInbox starved behind blocking fetch_pending: {:?}",
            started.elapsed()
        );
        assert_eq!(poll_ans.exit, 0);
        assert!(poll_ans.stdout.contains("urgent mid-turn msg"), "{}", poll_ans.stdout);

        let _ = release_tx.send(());
        fetch_handle.join().unwrap().unwrap();

        // Part B: client `Say` blocks inside RUDP on the gate socket -> concurrent `Status` & `PollInbox` respond immediately!
        let (entered_say_tx, entered_say_rx) = mpsc::channel();
        let (release_say_tx, release_say_rx) = mpsc::channel();
        {
            let g = engine.lock().unwrap();
            let chat_guard = g.chat_link.lock().unwrap();
            *chat_guard.entered_tx.lock().unwrap() = Some(entered_say_tx);
            *chat_guard.release_rx.lock().unwrap() = release_say_rx;
        }
        let sock_say = sock.clone();
        let say_handle = std::thread::spawn(move || {
            call_socket(
                &sock_say,
                &Request::Say {
                    room: "#swarm:gamecult.org".into(),
                    text: Some("slow say".into()),
                    resend: None,
                    pose: None,
                },
            )
        });
        entered_say_rx.recv_timeout(Duration::from_secs(2)).expect("Say did not enter Chat::send");

        let started_status = Instant::now();
        let status_ans = call_socket(&sock, &Request::Status {}).unwrap();
        assert!(
            started_status.elapsed() < Duration::from_secs(1),
            "Status starved behind blocking Say: {:?}",
            started_status.elapsed()
        );
        assert_eq!(status_ans.exit, 0);
        assert!(status_ans.stdout.contains("instance nibu"), "{}", status_ans.stdout);

        let _ = release_say_tx.send(());
        let say_ans = say_handle.join().unwrap().unwrap();
        assert_eq!(say_ans.exit, 0);
        assert!(say_ans.stdout.contains("Posted $sent-blocked"), "{}", say_ans.stdout);

        stop.store(true, Ordering::Release);
        srv_handle.join().unwrap().unwrap();
        // GateListener::Drop unlinked gate.sock on clean shutdown!
        assert!(!sock.exists(), "GateListener::Drop must unlink gate.sock on clean shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn instance_lock_rejects_double_instance_and_protects_gate_socket() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let sock = dir.path().join("sock").join("gate.sock");
        fs::create_dir_all(sock.parent().unwrap()).unwrap();
        fs::write(&sock, b"live-sentinel").unwrap();

        let lock1 = acquire_instance_lock(&state_dir).unwrap();
        let err = acquire_instance_lock(&state_dir).err().expect("second lock on same state_dir must fail");
        assert!(
            format!("{err:#}").contains("already holds lock"),
            "unexpected error: {err:#}"
        );

        // `serve_gate` must fail fast BEFORE touching `gate.sock`.
        let gate_err = serve_gate(cfg(&state_dir, None), MockChat::new(), &sock, || 1_767_250_000_000)
            .expect_err("serve_gate must refuse startup when instance lock is held");
        assert!(
            format!("{gate_err:#}").contains("already holds lock"),
            "unexpected serve_gate error: {gate_err:#}"
        );
        assert_eq!(
            fs::read(&sock).unwrap(),
            b"live-sentinel",
            "failed startup must not clobber live gate.sock"
        );

        drop(lock1);
        let _lock2 = acquire_instance_lock(&state_dir).expect("lock must succeed after first holder drops");
    }

    #[cfg(unix)]
    #[test]
    fn gate_listener_drop_unlinks_socket_file() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("gate.sock");
        let listener = bind_gate(&sock).unwrap();
        assert!(sock.exists());
        drop(listener);
        assert!(!sock.exists(), "GateListener::Drop must remove gate.sock");
    }

    #[test]
    fn poll_inbox_blocks_subagent_cid_before_init_and_delivers_to_root_after_init() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_260_000_000_u64;
        let mut engine = Engine::open(cfg(dir.path(), Some(10)), MockChat::new(), t0).unwrap();

        // Fresh turn: conversation_id is None until StreamEvent::Init arrives.
        engine.begin_turn(None, BTreeSet::new(), 0, BTreeSet::new());
        engine.stage_mid_turn_matrix(vec![delivery(
            1,
            "#swarm:gamecult.org",
            "$parent1",
            "@meta:x",
            t0 + 100,
            "parent-only message",
        )]);
        engine.stage_mid_turn_notices(
            vec![Label("n-parent".into())],
            vec![],
            BTreeSet::new(),
            "PARENT-NOTICE".into(),
        );

        // Subagent firing PreInvocation with a distinct conversationId before Init must NOT steal staged work!
        let sub_pre = engine
            .handle(
                Request::PollInbox { conversation_id: Some("cid-subagent".into()) },
                t0 + 120,
            )
            .unwrap();
        assert_eq!(sub_pre.exit, 0);
        assert_eq!(sub_pre.stdout, "", "subagent must not steal parent inbox before Init");

        // Init establishes the root session's conversation_id.
        engine.set_turn_conversation_id("cid-root".into());

        // Subagent is still blocked after Init.
        let sub_post = engine
            .handle(
                Request::PollInbox { conversation_id: Some("cid-subagent".into()) },
                t0 + 130,
            )
            .unwrap();
        assert_eq!(sub_post.exit, 0);
        assert_eq!(sub_post.stdout, "");

        // Root session receives all buffered staged matrix + notices intact!
        let root = engine
            .handle(
                Request::PollInbox { conversation_id: Some("cid-root".into()) },
                t0 + 140,
            )
            .unwrap();
        assert_eq!(root.exit, 0);
        assert!(root.stdout.contains("parent-only message"), "{}", root.stdout);
        assert!(root.stdout.contains("PARENT-NOTICE"), "{}", root.stdout);
    }

    #[test]
    fn fetch_pending_paginates_multi_page_and_caps_at_page_limit() {
        struct PagedChat {
            all: Vec<ChatDelivery>,
            page_size: usize,
            tail: Vec<TailLine>,
            tail_gaps: Vec<String>,
            calls: Mutex<Vec<u64>>,
        }

        impl Chat for PagedChat {
            fn pending(&self, after_seq: u64) -> Result<ChatPending> {
                self.calls.lock().unwrap().push(after_seq);
                let page: Vec<ChatDelivery> = self
                    .all
                    .iter()
                    .filter(|d| d.seq > after_seq)
                    .take(self.page_size)
                    .cloned()
                    .collect();
                let is_first = self.calls.lock().unwrap().len() == 1;
                Ok(ChatPending {
                    persona: "nibu".into(),
                    deliveries: page,
                    tail: is_first.then(|| self.tail.clone()),
                    tail_gaps: if is_first { self.tail_gaps.clone() } else { vec![] },
                })
            }
            fn send(&self, _: &ChatSendRequest) -> Result<ChatSendReceipt> { anyhow::bail!("unused") }
            fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> { anyhow::bail!("unused") }
            fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> { anyhow::bail!("unused") }
            fn redact(&self, _: &ChatRedactRequest) -> Result<ChatRedactReceipt> { anyhow::bail!("unused") }
            fn kick(&self, _: &ChatKickRequest) -> Result<ChatKickReceipt> { anyhow::bail!("unused") }
            fn ack(&self, _: u64) -> Result<()> { Ok(()) }
            fn read(&self, _: &ChatRead) -> Result<()> { Ok(()) }
        }

        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_270_000_000_u64;
        let deliveries: Vec<ChatDelivery> = (1..=5_u64)
            .map(|seq| delivery(seq, "#swarm:gamecult.org", &format!("$pg{seq}"), "@meta:x", t0 + seq, "hi"))
            .collect();
        let tail_line = TailLine {
            room: "#swarm:gamecult.org".into(),
            event_id: "$t1".into(),
            at_unix_ms: t0,
            sender: "@meta:x".into(),
            form: Form::Message,
            basis: None,
            body: "tail".into(),
            reply_to: ReplyLink::Absent,
        };
        let chat = PagedChat {
            all: deliveries,
            page_size: 2,
            tail: vec![tail_line.clone()],
            tail_gaps: vec!["#gap:gamecult.org".into()],
            calls: Mutex::new(Vec::new()),
        };
        let engine = Arc::new(Mutex::new(Engine::open(cfg(dir.path(), None), chat, t0).unwrap()));
        let combined = fetch_pending_shared(&engine).unwrap();
        let seqs: Vec<u64> = combined.deliveries.iter().map(|d| d.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
        assert_eq!(combined.tail, Some(vec![tail_line]));
        assert_eq!(combined.tail_gaps, vec!["#gap:gamecult.org".to_string()]);
        assert_eq!(
            *engine.lock().unwrap().chat().calls.lock().unwrap(),
            vec![0, 2, 4, 5],
            "expected paginated cursor progression until empty page"
        );

        // Bounded at FETCH_PENDING_MAX_PAGES (16) even if the mouth keeps returning new pages.
        let dir2 = tempfile::tempdir().unwrap();
        let many: Vec<ChatDelivery> = (1..=50_u64)
            .map(|seq| delivery(seq, "#swarm:gamecult.org", &format!("$m{seq}"), "@meta:x", t0 + seq, "hi"))
            .collect();
        let chat2 = PagedChat {
            all: many,
            page_size: 2,
            tail: vec![],
            tail_gaps: vec![],
            calls: Mutex::new(Vec::new()),
        };
        let engine2 = Engine::open(cfg(dir2.path(), None), chat2, t0).unwrap();
        let capped = engine2.fetch_pending().unwrap();
        assert_eq!(engine2.chat().calls.lock().unwrap().len(), FETCH_PENDING_MAX_PAGES);
        assert_eq!(capped.deliveries.len(), FETCH_PENDING_MAX_PAGES * 2);
    }

    #[test]
    fn concurrent_say_and_mod_actions_obey_daily_caps_without_toctou() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct BlockingCapChat {
            send_entered: Mutex<Option<mpsc::Sender<()>>>,
            send_release: Mutex<mpsc::Receiver<()>>,
            kick_entered: Mutex<Option<mpsc::Sender<()>>>,
            kick_release: Mutex<mpsc::Receiver<()>>,
            sent_count: std::sync::atomic::AtomicUsize,
            kick_count: std::sync::atomic::AtomicUsize,
        }

        impl Chat for BlockingCapChat {
            fn pending(&self, _after_seq: u64) -> Result<ChatPending> {
                Ok(ChatPending { persona: "nibu".into(), deliveries: vec![], tail: None, tail_gaps: vec![] })
            }
            fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
                self.sent_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(tx) = self.send_entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = self.send_release.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Ok(ChatSendReceipt {
                    request_id: request.request_id.clone(),
                    event_id: Some(format!("$ev-{}", request.request_id)),
                    refusal: None,
                    newer: vec![],
                })
            }
            fn open_direct(&self, _request: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
                anyhow::bail!("unused")
            }
            fn fetch(&self, _request: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
                anyhow::bail!("unused")
            }
            fn redact(&self, _request: &ChatRedactRequest) -> Result<ChatRedactReceipt> {
                anyhow::bail!("unused")
            }
            fn kick(&self, request: &ChatKickRequest) -> Result<ChatKickReceipt> {
                self.kick_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(tx) = self.kick_entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = self.kick_release.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Ok(ChatKickReceipt {
                    request_id: request.request_id.clone(),
                    outcome: KickOutcome::Kicked,
                    room_id: Some("!general:gamecult.org".into()),
                    audit_event_id: Some("$audit-kick".into()),
                })
            }
            fn ack(&self, _through_seq: u64) -> Result<()> { Ok(()) }
            fn read(&self, _read: &ChatRead) -> Result<()> { Ok(()) }
        }

        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_280_000_000_u64;
        let (send_entered_tx, send_entered_rx) = mpsc::channel();
        let (send_release_tx, send_release_rx) = mpsc::channel();
        let (kick_entered_tx, kick_entered_rx) = mpsc::channel();
        let (kick_release_tx, kick_release_rx) = mpsc::channel();
        let chat = BlockingCapChat {
            send_entered: Mutex::new(Some(send_entered_tx)),
            send_release: Mutex::new(send_release_rx),
            kick_entered: Mutex::new(Some(kick_entered_tx)),
            kick_release: Mutex::new(kick_release_rx),
            sent_count: std::sync::atomic::AtomicUsize::new(0),
            kick_count: std::sync::atomic::AtomicUsize::new(0),
        };
        let mut config = cfg(dir.path(), Some(1));
        config.mod_rooms = vec!["#general:gamecult.org".into()];
        config.daily_mod_cap = Some(1);
        let engine = Arc::new(Mutex::new(Engine::open(config, chat, t0).unwrap()));

        // 1. Concurrent cross-room Say under daily_cap=1 must allow exactly 1 send.
        let e1 = Arc::clone(&engine);
        let t_say = std::thread::spawn(move || {
            handle_shared(
                &e1,
                Request::Say {
                    room: "#room-a:gamecult.org".into(),
                    text: Some("first".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 10,
            )
        });
        send_entered_rx.recv_timeout(Duration::from_secs(2)).expect("first Say did not enter Chat::send");

        let second_say = handle_shared(
            &engine,
            Request::Say {
                room: "#room-b:gamecult.org".into(),
                text: Some("second".into()),
                resend: None,
                pose: None,
            },
            t0 + 20,
        )
        .unwrap();
        assert_eq!(second_say.exit, 1, "second concurrent Say must be refused: {}", second_say.stdout);
        assert!(second_say.stdout.contains("Refused daily_cap"), "{}", second_say.stdout);

        let _ = send_release_tx.send(());
        let first_say = t_say.join().unwrap().unwrap();
        assert_eq!(first_say.exit, 0, "{}", first_say.stdout);
        assert_eq!(engine.lock().unwrap().chat().sent_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(engine.lock().unwrap().state.daily_says.count, 1);

        // 2. Concurrent Kick under daily_mod_cap=1 must allow exactly 1 mod action.
        let e2 = Arc::clone(&engine);
        let t_kick = std::thread::spawn(move || {
            handle_shared(
                &e2,
                Request::Kick {
                    room: "#general:gamecult.org".into(),
                    user: "@spammer1:example.org".into(),
                    reason: "flooding".into(),
                },
                t0 + 30,
            )
        });
        kick_entered_rx.recv_timeout(Duration::from_secs(2)).expect("first Kick did not enter Chat::kick");

        let second_kick = handle_shared(
            &engine,
            Request::Kick {
                room: "#general:gamecult.org".into(),
                user: "@spammer2:example.org".into(),
                reason: "flooding".into(),
            },
            t0 + 40,
        )
        .unwrap();
        assert_eq!(second_kick.exit, 1, "second concurrent Kick must be refused: {}", second_kick.stdout);
        assert!(second_kick.stdout.contains("Refused DailyLimit"), "{}", second_kick.stdout);

        let _ = kick_release_tx.send(());
        let first_kick = t_kick.join().unwrap().unwrap();
        assert_eq!(first_kick.exit, 0, "{}", first_kick.stdout);
        assert_eq!(engine.lock().unwrap().chat().kick_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(engine.lock().unwrap().state.daily_mod_actions.count, 1);
    }

    #[test]
    fn concurrent_resend_while_in_flight_is_refused_and_never_double_counts_daily_says() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct BlockingSendChat {
            entered: Mutex<Option<mpsc::Sender<String>>>,
            release: Mutex<mpsc::Receiver<()>>,
            calls: std::sync::atomic::AtomicUsize,
        }

        impl Chat for BlockingSendChat {
            fn pending(&self, _after_seq: u64) -> Result<ChatPending> {
                Ok(ChatPending { persona: "nibu".into(), deliveries: vec![], tail: None, tail_gaps: vec![] })
            }
            fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(tx) = self.entered.lock().unwrap().take() {
                    let _ = tx.send(request.request_id.clone());
                }
                let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Ok(ChatSendReceipt {
                    request_id: request.request_id.clone(),
                    event_id: Some("$ev-once".into()),
                    refusal: None,
                    newer: vec![],
                })
            }
            fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> { anyhow::bail!("unused") }
            fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> { anyhow::bail!("unused") }
            fn redact(&self, _: &ChatRedactRequest) -> Result<ChatRedactReceipt> { anyhow::bail!("unused") }
            fn kick(&self, _: &ChatKickRequest) -> Result<ChatKickReceipt> { anyhow::bail!("unused") }
            fn ack(&self, _: u64) -> Result<()> { Ok(()) }
            fn read(&self, _: &ChatRead) -> Result<()> { Ok(()) }
        }

        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_767_290_000_000_u64;
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let chat = BlockingSendChat {
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(release_rx),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let engine = Arc::new(Mutex::new(Engine::open(cfg(dir.path(), Some(5)), chat, t0).unwrap()));

        let e1 = Arc::clone(&engine);
        let t_first = std::thread::spawn(move || {
            handle_shared(
                &e1,
                Request::Say {
                    room: "#swarm:gamecult.org".into(),
                    text: Some("hello".into()),
                    resend: None,
                    pose: None,
                },
                t0 + 10,
            )
        });
        let req_id = entered_rx.recv_timeout(Duration::from_secs(2)).expect("initial Say did not enter Chat::send");

        // Concurrent --resend of the same in-flight request_id must be refused immediately.
        let resend_ans = handle_shared(
            &engine,
            Request::Say {
                room: "#swarm:gamecult.org".into(),
                text: None,
                resend: Some(req_id.clone()),
                pose: None,
            },
            t0 + 20,
        )
        .unwrap();
        assert_eq!(resend_ans.exit, 1, "{}", resend_ans.stdout);
        assert!(resend_ans.stdout.contains("already in flight"), "{}", resend_ans.stdout);

        // Even if now_ms exceeds UNSETTLED_WINDOW_MS while the send is still in flight, a new Say must not clear pending_send.
        let late_new_say = handle_shared(
            &engine,
            Request::Say {
                room: "#swarm:gamecult.org".into(),
                text: Some("override".into()),
                resend: None,
                pose: None,
            },
            t0 + UNSETTLED_WINDOW_MS + 5_000,
        )
        .unwrap();
        assert_eq!(late_new_say.exit, 1, "{}", late_new_say.stdout);
        assert!(late_new_say.stdout.contains("already in flight"), "{}", late_new_say.stdout);

        let _ = release_tx.send(());
        let first_ans = t_first.join().unwrap().unwrap();
        assert_eq!(first_ans.exit, 0, "{}", first_ans.stdout);
        assert_eq!(engine.lock().unwrap().chat().calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(engine.lock().unwrap().state.daily_says.count, 1);
    }
}
