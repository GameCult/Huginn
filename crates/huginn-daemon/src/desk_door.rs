//! The desk door: the second door onto the one mind, a unix socket one peer may speak on.
//!
//! This module owns three things. Who may speak: the kernel's report of the connecting
//! process's uid must equal the configured one, and it is asked before a byte is read, so a
//! refused peer has nothing read and nothing written. The socket's life: bind, replace a stale
//! one, refuse a live one or a file that is not a socket, mode 0660, unlink on drop. And the
//! bounds: one request per connection, one reply, a header over `DESK_MAX_REQUEST_BYTES` refused
//! before anything is allocated, one `DESK_CONNECTION_DEADLINE` for the whole connection (every
//! read and write spends what is left of it, so a peer that trickles bytes is cut off at the
//! deadline like one that is silent), a reply past `DESK_MAX_RESPONSE_BYTES` refused by name (a read of one
//! fork past it is that fork's `fork_too_large`).
//!
//! The trust boundary of the reads (ruling `desk-read-visibility-withheld-ids`). The peer-uid check
//! IS the whole authentication: Huginn must be reachable only by Bifrost's peer-checked socket, so
//! the configured uid is Bifrost's and no other process's. `Forks` and `Fork` carry every decider's
//! note to whoever passes that check, and Bifrost strips notes at its own door (a stripped read
//! serves `note: null`, CultLib `fork-card.md`); a second reader of this socket is therefore a note
//! leak, and a deployment that gives the socket to any uid but Bifrost's has no reader check left.
//! Account ids are Huginn's to withhold: a reader whose `subject` is not in the call's `deciders`
//! gets `deciders` empty, `answerer` nil and the counts instead. The reads carry no `authority` (a
//! payload that names one is refused whole), and the door has no other way to ask who is reading.
//!
//! The listing gate: a reader who is not a decider sees a fork only while a `desk_listing` for it is
//! in force, and a fork it may not see reads `fork_unknown`, the same bytes as a missing one, on
//! every desk operation, a replay of a stored answer included. The door never writes a listing; it
//! arrives by the RUDP Admit door only. Unlisting is a `Withdrawn` resolution on the listing, and
//! admitting the listing again after that returns `AlreadyAdmitted` and the fork stays hidden:
//! relisting is withdrawing the withdrawal, not a second admission.
//!
//! It owns no rule. Which Mind method answers is `Daemon::handle_desk`'s; when the door is
//! served is `serve::run`'s, once per pass in the thread that owns the Mind. Socket accept,
//! peer-uid verification, framed reads, and framed writes run on dedicated desk I/O threads
//! with bounded queues and `DESK_CONNECTION_DEADLINE` per connection, so slow or stalled desk
//! peers never block the RUDP serve loop.
//!
//! The door keeps no request id: a retry after a lost reply is a new connection with the same
//! request, and the stored answer is what replays it, across a restart as well.

use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use cultnet_rs::{
    CultNetMessage, CultNetSchemaKind, CultNetSchemaRegistration, CultNetSchemaRegistry, CultNetTransportProfile, CultNetWireContract,
    TcpFramedTransportConnection, TcpFramedTransportProfileOptions, create_tcp_framed_transport_profile, decode_cultnet_message_from_slice,
    encode_cultnet_message_to_vec,
};
use huginn_mind::desk_wire::{
    DESK_MAX_REQUEST_BYTES, DESK_MAX_RESPONSE_BYTES, DESK_REQUEST_SCHEMA, DESK_REQUEST_SCHEMA_JSON, DESK_RESPONSE_SCHEMA,
    DESK_RESPONSE_SCHEMA_JSON, DESK_SERVICE_ID, DeskResponse, fork_too_large_read,
};
use huginn_mind::envelope::{OperationFailure, decode_desk_request, encode_desk_failure, encode_desk_response};
use huginn_mind::{MindRefusal, MindStore};
use rustix::net::sockopt::{Timeout, set_socket_timeout};

use crate::daemon::{Daemon, IndexSink};
use crate::serve::{MAX_ECHOED_FIELD_BYTES, overlong_echo};

/// How long one connection of the configured peer may live on a desk I/O
/// worker, reading, waiting for dispatch, and writing together.
pub const DESK_CONNECTION_DEADLINE: Duration = Duration::from_secs(1);

/// Parsed desk requests one main-loop pass dispatches, so a burst of desk
/// traffic cannot starve the RUDP doors.
pub const DESK_ACCEPTS_PER_PASS: u32 = 4;

/// Fixed I/O worker threads reading framed requests and writing replies off the
/// main RUDP serve loop. Sized at `2 * DESK_ACCEPTS_PER_PASS` so a burst larger
/// than one pass is already framed in `ready_rx` for the immediately following
/// pass without incurring an `idle_sleep` bubble.
const DESK_WORKERS: usize = (DESK_ACCEPTS_PER_PASS as usize) * 2;

/// Bounded capacity for accepted streams waiting for a worker and for parsed
/// requests waiting for the main loop to dispatch.
const DESK_QUEUE_CAP: usize = 16;

const ACCEPT_WAKE_INTERVAL: Duration = Duration::from_millis(50);

struct DeskWork {
    message: CultNetMessage,
    reply_tx: mpsc::SyncSender<CultNetMessage>,
    abandoned: Arc<AtomicBool>,
}

struct StreamQueue {
    closed: bool,
    streams: VecDeque<UnixStream>,
}

struct UnlinkOnDrop(Option<PathBuf>);

impl Drop for UnlinkOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

struct InFlightGuard(Arc<AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The listening desk door: a dedicated accept thread and fixed I/O worker pool
/// handling Unix-socket framing and timeouts off the RUDP serve loop, feeding
/// parsed requests to the main loop over a bounded channel.
pub struct DeskDoor {
    path: PathBuf,
    registry: CultNetSchemaRegistry,
    ready_rx: Option<mpsc::Receiver<DeskWork>>,
    ready_count: Arc<AtomicUsize>,
    in_flight: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
    stream_queue: Arc<(Mutex<StreamQueue>, Condvar)>,
    accept_thread: Option<JoinHandle<()>>,
}

/// What became of one connection. `Display` is the log line for the ones that are not answered.
#[derive(Debug, PartialEq, Eq)]
pub enum Served {
    Answered,
    /// The peer's uid is not the configured one: nothing was read or written.
    Refused { uid: u32, expected: u32 },
    /// The connection ended without a reply, and why.
    Dropped(String),
}

impl fmt::Display for Served {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answered => formatter.write_str("desk door answered a peer"),
            Self::Refused { uid, expected } => write!(formatter, "desk door refused a peer with uid {uid} (expects {expected})"),
            Self::Dropped(why) => write!(formatter, "desk door dropped a connection: {why}"),
        }
    }
}

/// The two desk contracts, as the door's catalog advertises them and nothing else.
pub fn desk_registry() -> Result<CultNetSchemaRegistry> {
    let mut registry = CultNetSchemaRegistry::new();
    for (schema_id, title, schema_json) in [
        (DESK_REQUEST_SCHEMA, "Huginn desk request", DESK_REQUEST_SCHEMA_JSON),
        (DESK_RESPONSE_SCHEMA, "Huginn desk response", DESK_RESPONSE_SCHEMA_JSON),
    ] {
        registry.register(CultNetSchemaRegistration {
            schema_id: schema_id.to_string(),
            kind: CultNetSchemaKind::WireMessage,
            wire_contracts: vec![CultNetWireContract::CultNetSchemaV0],
            schema_version: Some(schema_id.to_string()),
            document_type: None,
            title: Some(title.to_string()),
            schema_json: Some(schema_json.to_string()),
        })?;
    }
    Ok(registry)
}

/// Binds the desk socket. A path that exists and is not a socket is refused; a socket that
/// accepts a connection is a live server and is refused; a socket that refuses the connection is
/// stale and is replaced (`Mind::open`'s exclusive lock has already shown no live daemon of this
/// instance). The socket is then mode 0660 and non-blocking.
pub fn bind_desk(path: &Path, peer_uid: u32) -> Result<DeskDoor> {
    ensure!(path.is_absolute(), "the desk socket path must be absolute, got {}", path.display());
    ensure!(peer_uid != 0, "the desk peer uid must not be 0");
    match fs::symlink_metadata(path) {
        Ok(found) => {
            ensure!(found.file_type().is_socket(), "{} exists and is not a socket", path.display());
            match UnixStream::connect(path) {
                Ok(_) => bail!("{} is a live socket; another server holds it", path.display()),
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(path).with_context(|| format!("removing the stale socket {}", path.display()))?;
                }
                Err(error) => return Err(error).with_context(|| format!("probing the socket {}", path.display())),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    }
    let listener = UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    // The door owns the path from here, so a failure below still unlinks it on drop.
    let mut unlink_guard = UnlinkOnDrop(Some(path.to_path_buf()));
    fs::set_permissions(path, fs::Permissions::from_mode(0o660))
        .with_context(|| format!("setting the mode of {}", path.display()))?;
    set_socket_timeout(&listener, Timeout::Recv, Some(ACCEPT_WAKE_INTERVAL))
        .map_err(io::Error::from)
        .with_context(|| format!("setting accept timeout on {}", path.display()))?;
    let registry = desk_registry()?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let stream_queue = Arc::new((
        Mutex::new(StreamQueue { closed: false, streams: VecDeque::new() }),
        Condvar::new(),
    ));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let ready_count = Arc::new(AtomicUsize::new(0));
    let (ready_tx, ready_rx) = mpsc::sync_channel::<DeskWork>(DESK_QUEUE_CAP);

    for _ in 0..DESK_WORKERS {
        let worker_queue = Arc::clone(&stream_queue);
        let worker_tx = ready_tx.clone();
        let worker_ready = Arc::clone(&ready_count);
        let worker_in_flight = Arc::clone(&in_flight);
        std::thread::spawn(move || desk_worker_loop(worker_queue, worker_tx, worker_ready, worker_in_flight));
    }
    drop(ready_tx);

    let accept_shutdown = Arc::clone(&shutdown);
    let accept_queue = Arc::clone(&stream_queue);
    let accept_in_flight = Arc::clone(&in_flight);
    let accept_thread = std::thread::spawn(move || {
        desk_accept_loop(listener, peer_uid, accept_shutdown, accept_queue, accept_in_flight);
    });

    // Ownership transfers to `DeskDoor` (whose `Drop` joins `accept_thread` and unlinks `path`).
    unlink_guard.0.take();
    Ok(DeskDoor {
        path: path.to_path_buf(),
        registry,
        ready_rx: Some(ready_rx),
        ready_count,
        in_flight,
        shutdown,
        stream_queue,
        accept_thread: Some(accept_thread),
    })
}

fn desk_accept_loop(
    listener: UnixListener,
    peer_uid: u32,
    shutdown: Arc<AtomicBool>,
    stream_queue: Arc<(Mutex<StreamQueue>, Condvar)>,
    in_flight: Arc<AtomicUsize>,
) {
    while !shutdown.load(Ordering::Acquire) {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut
                    || error.kind() == io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(error) => {
                if !shutdown.load(Ordering::Acquire) {
                    eprintln!("huginn: the desk socket could not accept: {error}");
                    std::thread::sleep(Duration::from_millis(10));
                }
                continue;
            }
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let uid = match rustix::net::sockopt::socket_peercred(&stream) {
            Ok(credentials) => credentials.uid.as_raw(),
            Err(error) => {
                eprintln!("huginn: {}", Served::Dropped(format!("the peer's credentials could not be read: {error}")));
                continue;
            }
        };
        if uid != peer_uid {
            eprintln!("huginn: {}", Served::Refused { uid, expected: peer_uid });
            continue;
        }
        let mut guard = stream_queue.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.closed {
            break;
        }
        if guard.streams.len() >= DESK_QUEUE_CAP {
            drop(guard);
            eprintln!("huginn: {}", Served::Dropped("desk accept queue is full".into()));
            continue;
        }
        in_flight.fetch_add(1, Ordering::AcqRel);
        guard.streams.push_back(stream);
        drop(guard);
        stream_queue.1.notify_one();
    }
}

fn desk_worker_loop(
    stream_queue: Arc<(Mutex<StreamQueue>, Condvar)>,
    ready_tx: mpsc::SyncSender<DeskWork>,
    ready_count: Arc<AtomicUsize>,
    in_flight: Arc<AtomicUsize>,
) {
    loop {
        let stream = {
            let mut guard = stream_queue.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            while !guard.closed && guard.streams.is_empty() {
                guard = stream_queue.1.wait(guard).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if guard.closed {
                return;
            }
            guard.streams.pop_front()
        };
        let Some(stream) = stream else { continue };
        let _guard = InFlightGuard(Arc::clone(&in_flight));
        handle_desk_stream(stream, &ready_tx, &ready_count);
    }
}

fn handle_desk_stream(
    stream: UnixStream,
    ready_tx: &mpsc::SyncSender<DeskWork>,
    ready_count: &Arc<AtomicUsize>,
) {
    if let Err(error) = stream.set_nonblocking(false) {
        eprintln!("huginn: {}", Served::Dropped(format!("the stream could not be readied: {error}")));
        return;
    }
    let deadline = Instant::now() + DESK_CONNECTION_DEADLINE;
    let mut transport = TcpFramedTransportConnection::new(Deadlined::until(stream, deadline), profile());
    let frame = match transport.receive() {
        Ok(frame) => frame,
        Err(error) => {
            eprintln!("huginn: {}", Served::Dropped(format!("no whole frame arrived: {error:#}")));
            return;
        }
    };
    let message = match decode_cultnet_message_from_slice(&frame.payload, CultNetWireContract::CultNetSchemaV0) {
        Ok(message) => message,
        Err(error) => {
            eprintln!("huginn: {}", Served::Dropped(format!("a frame was not a CultNet message: {error:#}")));
            return;
        }
    };
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let abandoned = Arc::new(AtomicBool::new(false));
    match ready_tx.try_send(DeskWork {
        message,
        reply_tx,
        abandoned: Arc::clone(&abandoned),
    }) {
        Ok(()) => {
            ready_count.fetch_add(1, Ordering::AcqRel);
        }
        Err(mpsc::TrySendError::Full(_)) => {
            eprintln!("huginn: {}", Served::Dropped("desk request queue is full".into()));
            return;
        }
        Err(mpsc::TrySendError::Disconnected(_)) => return,
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        abandoned.store(true, Ordering::Release);
        eprintln!("huginn: {}", Served::Dropped("desk connection deadline elapsed before dispatch".into()));
        return;
    }
    let reply = match reply_rx.recv_timeout(remaining) {
        Ok(reply) => reply,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            abandoned.store(true, Ordering::Release);
            eprintln!("huginn: {}", Served::Dropped("desk dispatch timed out".into()));
            return;
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => return,
    };
    let bytes = match encode_cultnet_message_to_vec(&reply, CultNetWireContract::CultNetSchemaV0) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("huginn: {}", Served::Dropped(format!("the reply could not be encoded: {error:#}")));
            return;
        }
    };
    if let Err(error) = transport.send("schema", &bytes) {
        eprintln!("huginn: {}", Served::Dropped(format!("the reply was not delivered: {error:#}")));
    }
}

impl DeskDoor {
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub(crate) fn has_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) > 0
    }

    #[cfg(test)]
    pub(crate) fn ready_count(&self) -> usize {
        self.ready_count.load(Ordering::Acquire)
    }

    /// Non-blocking drain of at most `DESK_ACCEPTS_PER_PASS` already-read,
    /// peer-verified desk requests from the I/O worker channel. Dispatches each
    /// to `Daemon::handle_desk` and hands back its reply without ever blocking
    /// on Unix-socket I/O.
    pub fn serve_ready<S: MindStore, I: IndexSink<S>>(&mut self, daemon: &mut Daemon<S, I>, now: DateTime<Utc>) -> u32 {
        let Some(ready_rx) = &self.ready_rx else { return 0 };
        let mut taken = 0;
        while taken < DESK_ACCEPTS_PER_PASS {
            let work = match ready_rx.try_recv() {
                Ok(work) => work,
                Err(_) => break,
            };
            self.ready_count.fetch_sub(1, Ordering::AcqRel);
            if work.abandoned.load(Ordering::Acquire) {
                continue;
            }
            taken += 1;
            let reply = answer_desk_message(daemon, &self.registry, work.message, now);
            let _ = work.reply_tx.try_send(reply);
        }
        taken
    }
}

impl Drop for DeskDoor {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Drop the receiver first so any worker waiting on a reply unblocks immediately.
        self.ready_rx.take();
        {
            let mut guard = self.stream_queue.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.closed = true;
            let dropped = guard.streams.len();
            guard.streams.clear();
            if dropped > 0 {
                self.in_flight.fetch_sub(dropped, Ordering::AcqRel);
            }
        }
        self.stream_queue.1.notify_all();
        // Wake the blocking accept() call immediately instead of waiting for ACCEPT_WAKE_INTERVAL.
        let _ = UnixStream::connect(&self.path);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

fn profile() -> CultNetTransportProfile {
    create_tcp_framed_transport_profile(
        "huginn-desk",
        TcpFramedTransportProfileOptions { max_payload_bytes: Some(DESK_MAX_REQUEST_BYTES as u32), ..Default::default() },
    )
}

/// A stream whose every read and write is bounded by what is left of one deadline: the socket's
/// timeout is reset to the remainder before each call, so bytes arriving do not extend it.
pub(crate) struct Deadlined<St> {
    inner: St,
    deadline: Instant,
}

impl<St: AsFd> Deadlined<St> {
    pub(crate) fn new(inner: St, within: Duration) -> Self {
        Self::until(inner, Instant::now() + within)
    }

    pub(crate) fn until(inner: St, deadline: Instant) -> Self {
        Self { inner, deadline }
    }

    fn remaining(&self, which: Timeout) -> io::Result<()> {
        // Whole milliseconds: rustix rounds a sub-microsecond tail up into an out-of-range tv_usec.
        let left = Duration::from_millis(self.deadline.saturating_duration_since(Instant::now()).as_millis() as u64);
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        set_socket_timeout(&self.inner, which, Some(left)).map_err(io::Error::from)
    }
}

impl<St: Read + AsFd> Read for Deadlined<St> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.remaining(Timeout::Recv)?;
        self.inner.read(buf)
    }
}

impl<St: Write + AsFd> Write for Deadlined<St> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.remaining(Timeout::Send)?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// One connection: the peer first, before anything is read, then one frame in, one frame out,
/// all inside `DESK_CONNECTION_DEADLINE`. `ready` readies the stream for blocking I/O and runs
/// only after the peer is known to be the configured one.
pub fn serve_connection<St, S, I>(
    stream: St,
    peer_uid: u32,
    daemon: &mut Daemon<S, I>,
    registry: &CultNetSchemaRegistry,
    now: DateTime<Utc>,
    ready: impl FnOnce(&St) -> io::Result<()>,
) -> Served
where
    St: Read + Write + AsFd,
    S: MindStore,
    I: IndexSink<S>,
{
    let uid = match rustix::net::sockopt::socket_peercred(&stream) {
        Ok(credentials) => credentials.uid.as_raw(),
        Err(error) => return Served::Dropped(format!("the peer's credentials could not be read: {error}")),
    };
    if uid != peer_uid {
        return Served::Refused { uid, expected: peer_uid };
    }
    if let Err(error) = ready(&stream) {
        return Served::Dropped(format!("the stream could not be readied: {error}"));
    }
    let mut transport = TcpFramedTransportConnection::new(Deadlined::new(stream, DESK_CONNECTION_DEADLINE), profile());
    let frame = match transport.receive() {
        Ok(frame) => frame,
        Err(error) => return Served::Dropped(format!("no whole frame arrived: {error:#}")),
    };
    let message = match decode_cultnet_message_from_slice(&frame.payload, CultNetWireContract::CultNetSchemaV0) {
        Ok(message) => message,
        Err(error) => return Served::Dropped(format!("a frame was not a CultNet message: {error:#}")),
    };
    let reply = answer_desk_message(daemon, registry, message, now);
    let bytes = match encode_cultnet_message_to_vec(&reply, CultNetWireContract::CultNetSchemaV0) {
        Ok(bytes) => bytes,
        Err(error) => return Served::Dropped(format!("the reply could not be encoded: {error:#}")),
    };
    match transport.send("schema", &bytes) {
        Ok(()) => Served::Answered,
        Err(error) => Served::Dropped(format!("the reply was not delivered: {error:#}")),
    }
}

/// One message in, one message out. Nothing here reaches a mind except through
/// `Daemon::handle_desk`, and an envelope that does not decode never gets that far.
pub fn answer_desk_message<S: MindStore, I: IndexSink<S>>(
    daemon: &mut Daemon<S, I>,
    registry: &CultNetSchemaRegistry,
    message: CultNetMessage,
    now: DateTime<Utc>,
) -> CultNetMessage {
    let runtime_id = daemon.runtime_id();
    if let Some(field) = overlong_echo(&message) {
        return CultNetMessage::Error {
            error: format!("{DESK_SERVICE_ID} refuses a {field} over {MAX_ECHOED_FIELD_BYTES} bytes"),
            code: None,
            details: None,
        };
    }
    match &message {
        CultNetMessage::OperationRequest { message_id, operation, .. } => match decode_desk_request(&message) {
            Ok((message_id, request)) => {
                let operation = request.operation();
                let response = daemon.handle_desk(request, now);
                respond(&response, &message_id, operation, &runtime_id, DESK_MAX_RESPONSE_BYTES)
            }
            Err(failure) => encode_desk_failure(message_id, operation, &failure, &runtime_id),
        },
        CultNetMessage::SchemaCatalogRequest { .. } => match registry.create_catalog_response(&message) {
            Ok(reply) => bounded(reply, DESK_MAX_RESPONSE_BYTES, |size| CultNetMessage::Error {
                error: match size {
                    Ok(bytes) => format!("{DESK_SERVICE_ID} refuses a catalog reply of {bytes} bytes over {DESK_MAX_RESPONSE_BYTES}"),
                    Err(detail) => detail,
                },
                code: None,
                details: None,
            }),
            Err(error) => CultNetMessage::Error { error: format!("{error:#}"), code: None, details: None },
        },
        _ => CultNetMessage::Error {
            error: format!("{DESK_SERVICE_ID} answers cultnet.operation_request.v0 and cultnet.schema_catalog_request.v0"),
            code: None,
            details: None,
        },
    }
}

/// One answer as its message, or, past `limit` encoded, the refusal that names the size.
pub(crate) fn respond(response: &DeskResponse, message_id: &str, operation: &str, runtime_id: &str, limit: usize) -> CultNetMessage {
    let not_encodable = |detail: String| {
        encode_desk_failure(message_id, operation, &OperationFailure { code: "response-not-encodable".into(), message: detail }, runtime_id)
    };
    let reply = match encode_desk_response(message_id, operation, response, runtime_id) {
        Ok(reply) => reply,
        Err(error) => return not_encodable(format!("{error:#}")),
    };
    bounded(reply, limit, |size| match size {
        Ok(bytes) => {
            // A read of one fork past the cap is that fork's refusal; every other reply is the generic one.
            let refusal = match response {
                DeskResponse::Fork { entry, .. } => DeskResponse::NotStored(fork_too_large_read(entry.card.fork_id.as_str())),
                _ => DeskResponse::Refused(MindRefusal::ResponseTooLarge { bytes: bytes as u64, limit: limit as u64 }),
            };
            encode_desk_response(message_id, operation, &refusal, runtime_id).unwrap_or_else(|error| not_encodable(format!("{error:#}")))
        }
        Err(detail) => not_encodable(detail),
    })
}

/// `reply` itself when it encodes to at most `limit` bytes. Otherwise what `refuse` makes of the
/// encoded size, or of the encoding error. Every reply the door sends passes here.
fn bounded(reply: CultNetMessage, limit: usize, refuse: impl FnOnce(Result<usize, String>) -> CultNetMessage) -> CultNetMessage {
    match encode_cultnet_message_to_vec(&reply, CultNetWireContract::CultNetSchemaV0) {
        Ok(bytes) if bytes.len() <= limit => reply,
        Ok(bytes) => refuse(Ok(bytes.len())),
        Err(error) => refuse(Err(format!("{error:#}"))),
    }
}
