//! The Persona organ's chat transport: CultNet RUDP to Bifrost's Matrix mouth.
//!
//! The mouth (Bifrost `tools/persona-matrix-mouth.mjs`, `persona-chat-documents.mjs`)
//! listens on loopback as a RUDP server. Its connection id is derived from the
//! chat credential, so a peer without the credential cannot open the session:
//! the first four bytes of the SHA-256 of the key file's text, trimmed, read big
//! endian (`connection_id`). Each request is a `cultnet.document_put_raw.v0`
//! message on the `schema` channel carrying one `chat_client` document as a
//! positional MessagePack tuple; the mouth answers a pending request with a
//! pending document and a send with a receipt, and answers an ack with nothing.
//! A request it rejects (another Persona's name, a malformed tuple) gets no
//! answer either, so every wait here is bounded by `reply_timeout`.
//!
//! The session opens on the first call and closes when `RudpChat` drops; a
//! start that dies between a send and its ack repeats the send with the same
//! request id, which the mouth treats as the same send (`chat_client`).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{SecondsFormat, Utc};
use cultnet_rs::{
    CultNetMessage, CultNetRawDocumentRecord, CultNetRawPayloadEncoding, CultNetRudpSocketTransportConnection, CultNetRudpSocketTransportOptions,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::chat_client::{
    ACK, Chat, ChatAck, ChatFetchReceipt, ChatFetchRequest, ChatKickReceipt, ChatKickRequest,
    ChatOpenDirectReceipt, ChatOpenDirectRequest, ChatPending, ChatPendingRequest, ChatRead,
    ChatRedactReceipt, ChatRedactRequest, ChatRefusal, ChatSendReceipt, ChatSendRequest,
    FETCH_RECEIPT, FETCH_REQUEST, KICK_RECEIPT, KICK_REQUEST, MouthRefused,
    OPEN_DIRECT_RECEIPT, OPEN_DIRECT_REQUEST, OPEN_DIRECT_REQUEST_V2, PENDING, PENDING_REQUEST,
    PENDING_REQUEST_V1, PENDING_REQUEST_V4, PENDING_V1, PENDING_V2, PENDING_V4, READ,
    REDACT_RECEIPT, REDACT_REQUEST, REFUSAL, Refusal, SEND_RECEIPT, SEND_REQUEST, SEND_REQUEST_V3,
    SEND_REQUEST_V4, decode, encode, reply_warnings,
};

/// The tag every chat document carries; the mouth refuses any other.
const TAG: &str = "cultnet.transport.rudp.v0";
/// The source role the mouth sees on a request.
const SOURCE_ROLE: &str = "persona-organ";
/// How long one datagram read waits before the loop polls resends.
const POLL: Duration = Duration::from_millis(20);
/// How soon an unacknowledged packet is sent again.
const RESEND_DELAY_MS: u64 = 50;
/// Maximum RUDP fragment size so datagrams stay under WireGuard's 1420 B MTU
/// (matching `huginn-daemon` and `eureka-state::HuginnClient`).
const MAX_FRAGMENT_BYTES: u32 = 1200;

/// The mouth's connection id for a chat credential: `sha256(key)` first four
/// bytes, big endian, where `key` is the credential file's text trimmed of
/// surrounding whitespace as the mouth reads it.
pub fn connection_id(key_file_text: &str) -> u32 {
    let digest = Sha256::digest(key_file_text.trim().as_bytes());
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
}

struct Link {
    transport: CultNetRudpSocketTransportConnection,
    runtime_id: String,
}

/// `Chat` over one RUDP session to the mouth of one Persona.
pub struct RudpChat {
    remote: SocketAddr,
    connection_id: u32,
    persona: String,
    reply_timeout: Duration,
    /// Ask for the answer with the reply link first. Off by default: a mouth that has not been told to answer it refuses the kind.
    reply_link: bool,
    /// Event ids whose dropped reply link has been warned of: one warning per event however often the answer is polled.
    warned: RefCell<BTreeSet<String>>,
    link: RefCell<Option<Link>>,
}

impl RudpChat {
    /// `remote` is the mouth's loopback address, `connection_id` the credential's
    /// (`connection_id`), `persona` the instance the mouth serves. Nothing is
    /// sent until the first call.
    pub fn new(remote: SocketAddr, connection_id: u32, persona: impl Into<String>, reply_timeout: Duration) -> Self {
        Self { remote, connection_id, persona: persona.into(), reply_timeout, reply_link: false, warned: RefCell::new(BTreeSet::new()), link: RefCell::new(None) }
    }

    /// Ask the mouth for the reply link (`chat_pending.v4`) first. A mouth that refuses the kind is asked the older way.
    pub fn with_reply_link(mut self, on: bool) -> Self {
        self.reply_link = on;
        self
    }

    /// How many distinct events this process has seen arrive with a reply link out of the mouth's contract, dropped.
    pub fn reply_defects(&self) -> usize {
        self.warned.borrow().len()
    }

    fn client_options(&self, runtime_id: String, socket: UdpSocket) -> CultNetRudpSocketTransportOptions {
        let mut options = CultNetRudpSocketTransportOptions::client(runtime_id, socket, self.remote, self.connection_id);
        options.resend_delay_ms = RESEND_DELAY_MS;
        options.max_fragment_bytes = Some(MAX_FRAGMENT_BYTES);
        options
    }

    fn disconnect_error(transport: &CultNetRudpSocketTransportConnection, context: &str) -> anyhow::Error {
        let detail = transport
            .disconnect_reason()
            .filter(|reason| !reason.is_empty())
            .map(|reason| format!(": {}", String::from_utf8_lossy(reason)))
            .unwrap_or_default();
        anyhow!("{context}{detail}")
    }

    fn open(&self) -> Result<Link> {
        let bind: SocketAddr = if self.remote.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0_u16; 8], 0).into() };
        let socket = UdpSocket::bind(bind).context("the chat socket could not be opened")?;
        socket.set_read_timeout(Some(POLL))?;
        let runtime_id = format!("mind-persona-{}", self.persona);
        let options = self.client_options(runtime_id.clone(), socket);
        let mut transport = CultNetRudpSocketTransportConnection::new(options)?;
        transport.connect(Vec::new())?;
        let deadline = Instant::now() + self.reply_timeout;
        while !transport.connected() {
            if transport.disconnect_reason().is_some() {
                return Err(Self::disconnect_error(&transport, "the chat mouth refused the session"));
            }
            if Instant::now() >= deadline {
                bail!("the chat mouth did not accept the session");
            }
            transport.receive_once()?;
            if !transport.connected() && transport.disconnect_reason().is_some() {
                return Err(Self::disconnect_error(&transport, "the chat mouth refused the session"));
            }
            transport.poll_resends()?;
        }
        Ok(Link { transport, runtime_id })
    }

    /// Puts one document and, when `answer` names (kind, record key) pairs, waits for
    /// the document the mouth answers it with. Documents of other kinds or keys
    /// (a late receipt of an earlier send) are skipped.
    ///
    /// A failed exchange drops the link: a restarted mouth silently ignores packets from a sender it has not connected, so a held link
    /// would time out on every call after it. The next call opens a fresh one. Nothing is repeated on it: the caller's request id is
    /// what makes a repeat of a send the same send.
    fn exchange<T: Serialize>(&self, kind: &str, record_key: &str, document: &T, answer: Option<&[(&str, &str)]>) -> Result<Option<(String, Vec<u8>)>> {
        let result = self.exchange_on_link(kind, record_key, document, answer);
        if result.is_err()
            && let Some(mut link) = self.link.borrow_mut().take()
        {
            let _ = link.transport.disconnect(Vec::new());
        }
        result
    }

    fn exchange_on_link<T: Serialize>(&self, kind: &str, record_key: &str, document: &T, answer: Option<&[(&str, &str)]>) -> Result<Option<(String, Vec<u8>)>> {
        let mut slot = self.link.borrow_mut();
        if slot.is_none() {
            *slot = Some(self.open()?);
        }
        let link = slot.as_mut().ok_or_else(|| anyhow!("the chat session is not open"))?;
        let message = CultNetMessage::DocumentPutRaw {
            message_id: format!("{kind}:{record_key}"),
            document: CultNetRawDocumentRecord {
                schema_id: kind.to_string(),
                record_key: record_key.to_string(),
                stored_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                payload_encoding: CultNetRawPayloadEncoding::Messagepack,
                payload: encode(document)?,
                source_runtime_id: Some(link.runtime_id.clone()),
                source_agent_id: Some(self.persona.clone()),
                source_role: Some(SOURCE_ROLE.to_string()),
                tags: Some(vec![TAG.to_string()]),
            },
        };
        link.transport.send_schema_message(&message)?;
        let deadline = Instant::now() + self.reply_timeout;
        let Some(answers) = answer else {
            // Nothing is answered; the ack is done when the mouth has the packet.
            let left = deadline.saturating_duration_since(Instant::now());
            link.transport.flush_reliable(left)?;
            return Ok(None);
        };
        loop {
            if !link.transport.connected() {
                return Err(Self::disconnect_error(&link.transport, &format!("the chat mouth disconnected during {kind}")));
            }
            if Instant::now() >= deadline {
                bail!("the chat mouth did not answer {kind}");
            }
            link.transport.poll_resends()?;
            if let Some(CultNetMessage::DocumentPutRaw { document, .. }) = link.transport.receive_schema_message_once()? {
                let tagged = document.tags.as_deref() == Some(&[TAG.to_string()][..]);
                if tagged && answers.contains(&(document.schema_id.as_str(), document.record_key.as_str())) {
                    return Ok(Some((document.schema_id, document.payload)));
                }
            } else if !link.transport.connected() {
                return Err(Self::disconnect_error(&link.transport, &format!("the chat mouth disconnected during {kind}")));
            }
        }
    }

    fn call<Q: Serialize, A: DeserializeOwned>(&self, kind: &str, key: &str, request: &Q, answer: (&str, &str)) -> Result<A> {
        let (_, payload) = self.exchange(kind, key, request, Some(&[answer]))?.ok_or_else(|| anyhow!("no answer payload"))?;
        decode(&payload)
    }

    fn call_with_refusal<Q: Serialize, A: DeserializeOwned>(
        &self,
        op: &str,
        req_kind: &str,
        receipt_kind: &str,
        request_id: &str,
        request: &Q,
    ) -> Result<A> {
        let p = self.persona.as_str();
        let answers = [(receipt_kind, request_id), (REFUSAL, p)];
        let (kind, payload) = self
            .exchange(req_kind, request_id, request, Some(&answers))?
            .ok_or_else(|| anyhow!("no answer payload"))?;
        if kind == REFUSAL {
            let refusal: ChatRefusal = decode(&payload)?;
            if refusal.persona != self.persona || refusal.refusal != Refusal::UnknownKind {
                bail!("the mouth refused the {op}: {}", refusal.refusal.name());
            }
            return Err(MouthRefused(refusal.refusal).into());
        }
        decode(&payload)
    }

    fn send_without_pose(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        if request.resend {
            // A mouth that does not serve v3 answers `UnknownKind` keyed by the persona: heard here, the resend is known not made.
            let answers = [(SEND_RECEIPT, request.request_id.as_str()), (REFUSAL, self.persona.as_str())];
            let (kind, payload) = self.exchange(SEND_REQUEST_V3, &request.request_id, request, Some(&answers))?.ok_or_else(|| anyhow!("no answer payload"))?;
            if kind == REFUSAL {
                bail!("the mouth refused the resend: {}", decode::<ChatRefusal>(&payload)?.refusal.name());
            }
            decode(&payload)
        } else {
            self.call(SEND_REQUEST, &request.request_id, request, (SEND_RECEIPT, &request.request_id))
        }
    }
}

impl Chat for RudpChat {
    fn pending(&self, after_seq: u64) -> Result<ChatPending> {
        let request = ChatPendingRequest { persona: self.persona.clone(), after_seq };
        let p = self.persona.as_str();
        let answers = [(PENDING_V4, p), (PENDING, p), (PENDING_V2, p), (PENDING_V1, p), (REFUSAL, p)];
        // The newest kind first; a mouth that does not serve it answers `UnknownKind`, and is asked the next older way: v4 (reply link,
        // only when on), v2 (addressing facts), v1 (none).
        let asks: &[&str] = if self.reply_link { &[PENDING_REQUEST_V4, PENDING_REQUEST, PENDING_REQUEST_V1] } else { &[PENDING_REQUEST, PENDING_REQUEST_V1] };
        let mut asked = asks.iter();
        let (mut kind, mut payload) = self.exchange(asked.next().expect("at least one kind"), p, &request, Some(&answers))?.ok_or_else(|| anyhow!("no answer payload"))?;
        while kind == REFUSAL && decode::<ChatRefusal>(&payload)?.refusal == Refusal::UnknownKind {
            let Some(older) = asked.next() else { break };
            (kind, payload) = self.exchange(older, p, &request, Some(&answers))?.ok_or_else(|| anyhow!("no answer payload"))?;
        }
        if kind == REFUSAL {
            let refusal: ChatRefusal = decode(&payload)?;
            bail!("the mouth refused the pending request: {}", refusal.refusal.name());
        }
        let pending: ChatPending = decode(&payload)?;
        if pending.persona != self.persona {
            bail!("the mouth answered for another Persona");
        }
        for line in reply_warnings(&pending, &mut self.warned.borrow_mut()) {
            eprintln!("mind-chat: {line}");
        }
        Ok(pending)
    }

    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        let receipt: ChatSendReceipt = if request.pose.is_some() {
            let answers = [(SEND_RECEIPT, request.request_id.as_str()), (REFUSAL, self.persona.as_str())];
            let (kind, payload) = self.exchange(SEND_REQUEST_V4, &request.request_id, request, Some(&answers))?.ok_or_else(|| anyhow!("no answer payload"))?;
            if kind == REFUSAL {
                let refusal: ChatRefusal = decode(&payload)?;
                if refusal.persona == self.persona && refusal.refusal == Refusal::UnknownKind {
                    eprintln!("mind-chat: mouth refused {SEND_REQUEST_V4} (UnknownKind); retrying without pose");
                    let fallback = ChatSendRequest { pose: None, ..request.clone() };
                    self.send_without_pose(&fallback)?
                } else {
                    bail!("the mouth refused the send: {}", refusal.refusal.name());
                }
            } else {
                decode(&payload)?
            }
        } else {
            self.send_without_pose(request)?
        };
        if receipt.request_id != request.request_id {
            bail!("the mouth answered another send");
        }
        Ok(receipt)
    }

    fn open_direct(&self, request: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
        // A mouth that does not serve the kind answers with a refusal keyed by the persona, not by the request: heard here,
        // it ends the wait, and the open is known not to have been sent.
        let p = self.persona.as_str();
        let answers = [(OPEN_DIRECT_RECEIPT, request.request_id.as_str()), (REFUSAL, p)];
        let (kind, payload) = if request.pose.is_some() {
            let (kind, payload) = self.exchange(OPEN_DIRECT_REQUEST_V2, &request.request_id, request, Some(&answers))?.ok_or_else(|| anyhow!("no answer payload"))?;
            if kind == REFUSAL {
                let refusal: ChatRefusal = decode(&payload)?;
                if refusal.persona == self.persona && refusal.refusal == Refusal::UnknownKind {
                    eprintln!("mind-chat: mouth refused {OPEN_DIRECT_REQUEST_V2} (UnknownKind); retrying without pose");
                    let fallback = ChatOpenDirectRequest { pose: None, ..request.clone() };
                    self.exchange(OPEN_DIRECT_REQUEST, &fallback.request_id, &fallback, Some(&answers))?.ok_or_else(|| anyhow!("no answer payload"))?
                } else {
                    bail!("the mouth refused the open: {}", refusal.refusal.name());
                }
            } else {
                (kind, payload)
            }
        } else {
            self.exchange(OPEN_DIRECT_REQUEST, &request.request_id, request, Some(&answers))?.ok_or_else(|| anyhow!("no answer payload"))?
        };
        if kind == REFUSAL {
            let refusal: ChatRefusal = decode(&payload)?;
            if refusal.persona != self.persona || refusal.refusal != Refusal::UnknownKind {
                bail!("the mouth refused the open: {}", refusal.refusal.name());
            }
            return Err(MouthRefused(refusal.refusal).into());
        }
        let receipt: ChatOpenDirectReceipt = decode(&payload)?;
        if receipt.request_id != request.request_id {
            bail!("the mouth answered another open");
        }
        Ok(receipt)
    }

    fn fetch(&self, request: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
        // As an open: a mouth that does not serve the kind answers a refusal keyed by the persona, and the fetch is known not sent.
        let receipt: ChatFetchReceipt = self.call_with_refusal("fetch", FETCH_REQUEST, FETCH_RECEIPT, &request.request_id, request)?;
        if receipt.request_id != request.request_id {
            bail!("the mouth answered another fetch");
        }
        Ok(receipt)
    }

    fn redact(&self, request: &ChatRedactRequest) -> Result<ChatRedactReceipt> {
        let receipt: ChatRedactReceipt = self.call_with_refusal("redact", REDACT_REQUEST, REDACT_RECEIPT, &request.request_id, request)?;
        if receipt.request_id != request.request_id {
            bail!("the mouth answered another redact");
        }
        Ok(receipt)
    }

    fn kick(&self, request: &ChatKickRequest) -> Result<ChatKickReceipt> {
        let receipt: ChatKickReceipt = self.call_with_refusal("kick", KICK_REQUEST, KICK_RECEIPT, &request.request_id, request)?;
        if receipt.request_id != request.request_id {
            bail!("the mouth answered another kick");
        }
        Ok(receipt)
    }

    fn ack(&self, through_seq: u64) -> Result<()> {
        let ack = ChatAck { persona: self.persona.clone(), through_seq };
        self.exchange(ACK, &format!("{}:{through_seq}", self.persona), &ack, None).map(|_| ())
    }

    fn read(&self, read: &ChatRead) -> Result<()> {
        self.exchange(READ, &format!("{}:{}", self.persona, read.event_id), read, None).map(|_| ())
    }
}

impl Drop for RudpChat {
    fn drop(&mut self) {
        if let Some(mut link) = self.link.borrow_mut().take() {
            let _ = link.transport.disconnect(Vec::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use cultnet_rs::{CultNetRudpServerEvent, CultNetRudpServerHub, CultNetRudpServerHubOptions};

    use super::*;

    #[test]
    fn client_options_fragment_under_wireguard_mtu() {
        let remote: SocketAddr = ([127, 0, 0, 1], 17884).into();
        let chat = RudpChat::new(remote, 0x1234_5678, "nibu", Duration::from_secs(5));
        let socket = UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let options = chat.client_options("mind-persona-nibu".into(), socket);
        assert_eq!(options.max_fragment_bytes, Some(1200));
        assert_eq!(options.max_fragment_bytes, Some(MAX_FRAGMENT_BYTES));
    }

    #[test]
    fn exchange_fails_fast_when_mouth_disconnects() {
        let conn_id = connection_id("test-disconnect-key");
        let server_sock = UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        server_sock.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let server_addr = server_sock.local_addr().unwrap();
        let mut hub_options = CultNetRudpServerHubOptions::new("mouth-test", server_sock, conn_id);
        hub_options.max_fragment_bytes = Some(MAX_FRAGMENT_BYTES);
        let mut hub = CultNetRudpServerHub::new(hub_options).unwrap();

        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let _ = hub.poll_resends();
                if let Ok(Some(CultNetRudpServerEvent::Frame { session, .. })) = hub.receive_event_once() {
                    let _ = hub.disconnect(&session, b"mouth-restarting".to_vec());
                    return;
                }
            }
        });

        // Give a 10s reply timeout; disconnect must fail fast (<< 2s) and drop the dead link.
        let chat = RudpChat::new(server_addr, conn_id, "nibu", Duration::from_secs(10));
        let started = Instant::now();
        let err = chat.pending(0).unwrap_err();
        let elapsed = started.elapsed();
        server.join().unwrap();

        assert!(
            elapsed < Duration::from_secs(2),
            "expected fast-fail on disconnect, took {elapsed:?} (err={err:#})"
        );
        let msg = format!("{err:#}");
        assert!(msg.contains("disconnected"), "expected disconnect error, got: {msg}");
        assert!(msg.contains("mouth-restarting"), "expected disconnect reason, got: {msg}");
        assert!(chat.link.borrow().is_none(), "failed exchange must drop dead link");
    }
}
