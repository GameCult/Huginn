//! The organ's request and response vocabulary: one operation per `Mind`
//! method and `whoami`. Payloads are the admission and read types unchanged.
//! The daemon carries these in CultNet's operation envelope; the client
//! constructs them. Nothing here validates a document, derives a status or
//! names a transport.

use cultcache_rs::DatabaseEntry;
use cultnet_rs::{CultMeshCdnArtifactManifest, Selection};
use eureka_pipeline::{Label, Line, MemoryOrigin, OrgRepo, PIPELINE_SCHEMA_EPOCH, Para, PipelineKind, PipelineRef, Short, Slug};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::admission::{PipelineAdmissionBatch, PipelineAdmissionOutcome};
use crate::face_notice::{AckFaceNoticesOutcome, FaceNotice, NotifyFaceOutcome};
use crate::mind::Mind;
use crate::persona::{PersonaPutOutcome, PersonaStateView};
use crate::query::{PipelineDocumentView, PipelineSelectionPage, RootTouched, SemanticQuery};
use crate::receipt::{HuginnCommitReceipt, PipelineProvenance};
use crate::refusal::MindRefusal;
use crate::self_session::{RegisterSelfOutcome, SelfSession, SelfSessionSummary, UnregisterSelfOutcome};
use crate::store::MindStore;

/// The envelope's `service_id`: one service, one mind, whichever mind the
/// process opened.
pub const MIND_SERVICE_ID: &str = "huginn.mind";
pub const MIND_REQUEST_SCHEMA: &str = "huginn.mind_request.v1";
pub const MIND_RESPONSE_SCHEMA: &str = "huginn.mind_response.v1";

/// The largest answer that is deferred rather than refused, measured on the
/// encoded payload. The daemon refuses past it and a client caps its fetch at
/// it, so both sides read one number.
pub const MAX_DEFERRED_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// The published JSON schema of each wire type, as the catalog advertises it.
/// The files are derived from the types below and pinned byte for byte by
/// `published_wire_schemas_match_derivation`, so the catalog cannot advertise
/// a shape the crate does not speak.
pub const MIND_REQUEST_SCHEMA_JSON: &str =
    include_str!("../../../schemas/cultnet/huginn.mind_request.v1.schema.json");
pub const MIND_RESPONSE_SCHEMA_JSON: &str =
    include_str!("../../../schemas/cultnet/huginn.mind_response.v1.schema.json");

/// The request's `selection` is CultNet's, and its published schema is
/// CultLib's: a `$ref` to the `$id` it publishes, so one owner holds the
/// selection's shape and nothing here copies it.
fn selection_ref(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "$ref": "https://github.com/GameCult/CultLib/contracts/cultnet/cultnet.selection.schema.json"
    })
}

/// The deferred answer's manifest is CultMesh's own type, a positional array
/// the C# reference defines (`CultMeshCdnArtifactManifest`, schema version
/// `gamecult.mesh.cdn_artifact_manifest.v1`). CultLib publishes no JSON schema
/// for it, so the schema says what the reference says: an array of its ten
/// fields in order, and nothing here copies their meaning.
fn manifest_array(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "description": "gamecult.mesh.cdn_artifact_manifest.v1, the C# reference's CultMeshCdnArtifactManifest as its positional array: [artifactId, kind, version, contentHash, sizeBytes, mimeType, createdAtUtc, chunks[[chunkHash, offset, sizeBytes, recordKey]], tags, metadata].",
        "type": "array"
    })
}

/// Every operation a mind answers. `Admit` carries the batch whole because the
/// batch already names the instance and the asker; a second `instance` beside
/// it would be two declarations. Every read names the instance because ruling
/// 14 refuses another mind's identity whatever the transport, and a read of
/// the wrong mind is that same collision on the read side. `Whoami` names
/// none: it is how a client learns which mind it reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HuginnMindRequest {
    Whoami,
    Admit(PipelineAdmissionBatch),
    View { instance: Slug, id: PipelineRef },
    Query {
        instance: Slug,
        #[schemars(schema_with = "selection_ref")]
        selection: Selection,
        semantic: Option<SemanticQuery>,
    },
    /// The mind's persona document, if one is stored.
    PersonaGet { instance: Slug },
    /// Replaces the mind's persona document whole. `expected_updated_at` is
    /// the stored document's `updatedAt`, none for the first put. The
    /// provenance is the asker's, as for `Admit`.
    PersonaPut {
        instance: Slug,
        provenance: PipelineProvenance,
        state: Value,
        expected_updated_at: Option<String>,
    },
    /// Semantic search over the source index: the public forge repos' code and
    /// docs, which no mind holds. The daemon embeds the text and asks the
    /// index it does not write.
    SearchSources { instance: Slug, query: SourceQuery },
    /// Search of the chat index: chunks of the rooms the Minds are meant to
    /// have, by room, by time span and by meaning. Read-only, like
    /// `SearchSources`, and queued with it.
    SearchChat { instance: Slug, query: ChatQuery },
    /// A chat message and its neighbours in the same room, read from the chat
    /// index (never from Synapse), by the event id a chat hit cites.
    ChatWindow { instance: Slug, query: ChatWindowQuery },
    /// What others did in `repos` on the forge since the `after` cursor: the
    /// daemon reads the forge and no document of the mind, and answers
    /// `Refused(Unavailable)` when it has no forge or the forge does not answer
    /// in time. The repos are the asker's to name (her stewardships); the
    /// instance's own login is dropped from the answer.
    StewardedActivity { instance: Slug, repos: Vec<OrgRepo>, after: Option<u64> },
    /// Every root the mind holds a document under, with its newest admission and a campaign's repos in force: the mind's own
    /// records, one pass at the head.
    RootsTouched { instance: Slug },
    /// Escalates a follow-up brief from a Persona session to Self on the persona door.
    EscalateGoal {
        instance: Slug,
        provenance: PipelineProvenance,
        campaign: Slug,
        label: Label,
        repo: OrgRepo,
        item: Line,
        why_it_can_wait: Line,
        origin: Option<MemoryOrigin>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<Slug>,
    },
    /// Queues a Self -> Face notice on the full door.
    NotifyFace {
        instance: Slug,
        provenance: PipelineProvenance,
        id: Label,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room: Option<Short>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answers: Vec<PipelineRef>,
        text: Para,
    },
    /// Lists pending Self -> Face notices (usable over the persona door).
    PendingFaceNotices { instance: Slug },
    /// Marks pending Self -> Face notices acknowledged (usable over the persona door).
    AckFaceNotices {
        instance: Slug,
        provenance: PipelineProvenance,
        ids: Vec<Label>,
    },
    /// Registers or updates an active Self session (full door only).
    RegisterSelf {
        instance: Slug,
        provenance: PipelineProvenance,
        label: Label,
        conversation_id: Short,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rooms: Vec<Short>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repos: Vec<OrgRepo>,
        #[serde(default)]
        is_default: bool,
    },
    /// Marks a registered Self session inactive (full door only).
    UnregisterSelf {
        instance: Slug,
        provenance: PipelineProvenance,
        label: Label,
    },
    /// Lists active registered Self sessions (full door returns `SelfSessions`;
    /// persona door returns redacted `SelfSessionSummaries`).
    ListSelfSessions { instance: Slug },
}

/// The most repos one activity read names.
pub const ACTIVITY_REPOS_MAX: usize = 64;

/// What a pull-request event did. The words are the forge's op names, nothing
/// a person wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum PrAction {
    Opened,
    Merged,
    Closed,
    Reopened,
    Commented,
    Approved,
    Rejected,
    AutoMerge,
}

/// What an event was. No field carries text a person wrote: a title, a comment
/// or a commit message is another person's word and has no place here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RepoChange {
    /// A push to the repo's default branch of `commits` commits.
    Pushed { commits: u32 },
    Pr { number: u32, action: PrAction },
}

/// One thing someone else did in a repo of the asker's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoEvent {
    /// The forge's own monotonic feed id.
    pub id: u64,
    /// When it happened, Unix milliseconds.
    pub at: u64,
    pub repo: OrgRepo,
    /// The forge login that did it.
    pub actor: Short,
    pub change: RepoChange,
}

/// A pull request open on the forge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenPr {
    pub repo: OrgRepo,
    pub number: u32,
    pub author: Short,
    /// Unix milliseconds.
    pub updated_at: u64,
}

/// The answer to an activity read. `events` are other people's changes only,
/// the asker's own login already dropped, and on a read with no `after` only
/// those of the last 72 hours: the reader filters nothing again. `head` is the
/// newest feed id the read saw in those repos, whether or not any event
/// survived the filter, an entry older than the window too: the cursor to ask
/// `after` next. `capped` names the repos whose feed the read stopped reading at its page limit: their older entries were not read.
/// `open_prs` comes only on a read with no `after`; `unseen` and `moved` come on every read, because a repo can go dark in the middle of a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoActivity {
    pub head: u64,
    pub events: Vec<RepoEvent>,
    pub capped: Vec<OrgRepo>,
    pub open_prs: Vec<OpenPr>,
    /// Repos asked about that the anonymous read cannot see: their feed answered 404 or a redirect, and on a read with no `after` the org listing does not hold them either. A repo the listing holds whose feed is dark, and a read with an `after` in which every repo is dark, are not told here: they fail the read.
    pub unseen: Vec<OrgRepo>,
    /// Of those, the ones whose feed answered a redirect to the forge's own feed route for another repo. The redirect is not followed; a `Location` that is anything else names nothing.
    pub moved: Vec<RepoMoved>,
}

/// A redirect the forge answered for a repo's feed: it points at `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoMoved {
    pub from: OrgRepo,
    pub to: OrgRepo,
}

/// Published wire schema byte caps (`Line.maxLength = 1000`, `Short.maxLength = 200`).
pub const LINE_MAX_BYTES: usize = 1_000;
pub const SHORT_MAX_BYTES: usize = 200;

/// The most hits a source search answers.
pub const SOURCE_TOP_K_MAX: u32 = 50;

/// The most texts one source search takes.
pub const SOURCE_TEXTS_MAX: usize = 8;

/// A source search: the texts to find chunks near (one to `SOURCE_TEXTS_MAX`,
/// each a topic; several answer with their ranked lists fused), how many,
/// optionally the one forge repo (by name) to look in, and whether to look
/// only in repos' front-page files (`FRONT_PAGE_FILES` at the repo root). An
/// old client's request has no `front` and means false.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceQuery {
    /// Transitional: an old client's single text, read as `texts` of one. Exactly
    /// one of `text` and `texts` is given. To be deleted once no client sends it.
    #[serde(default)]
    pub text: Line,
    /// The topics to search by, one to `SOURCE_TEXTS_MAX`.
    #[serde(default)]
    pub texts: Vec<Line>,
    pub top_k: u32,
    pub repo: Option<Short>,
    #[serde(default)]
    pub front: bool,
}

impl SourceQuery {
    /// The door: exactly one of `text` and `texts`, each text saying something,
    /// at most `SOURCE_TEXTS_MAX` texts, and between one and
    /// `SOURCE_TOP_K_MAX` hits. A refusal names the field.
    pub fn check(&self) -> Result<(), MindRefusal> {
        let refused = |field: &str, value: Option<String>, message: &str| MindRefusal::SelectionInvalid {
            field: field.into(),
            value,
            message: message.into(),
        };
        if !self.text.0.is_empty() && !self.texts.is_empty() {
            return Err(refused("texts", Some(self.texts.len().to_string()), "a source search takes `text` or `texts`, not both"));
        }
        if self.texts.is_empty() && self.text.0.is_empty() {
            return Err(refused("texts", None, "a source search needs texts to find"));
        }
        if self.texts.is_empty() && self.text.0.trim().is_empty() {
            return Err(refused("text", None, "a source search needs text to find"));
        }
        if self.text.0.len() > LINE_MAX_BYTES {
            return Err(refused("text", Some(self.text.0.len().to_string()), "a source search text is at most 1000 bytes"));
        }
        if self.texts.len() > SOURCE_TEXTS_MAX {
            return Err(refused("texts", Some(self.texts.len().to_string()), "a source search takes 1 to 8 texts"));
        }
        if self.texts.iter().any(|text| text.0.trim().is_empty()) {
            return Err(refused("texts", None, "every text of a source search says something"));
        }
        if let Some(too_long) = self.texts.iter().find(|text| text.0.len() > LINE_MAX_BYTES) {
            return Err(refused("texts", Some(too_long.0.len().to_string()), "every text of a source search is at most 1000 bytes"));
        }
        if !(1..=SOURCE_TOP_K_MAX).contains(&self.top_k) {
            return Err(refused("top_k", Some(self.top_k.to_string()), "a source search asks for 1 to 50 hits"));
        }
        if self.repo.as_ref().is_some_and(|repo| repo.0.trim().is_empty()) {
            return Err(refused("repo", None, "a repo filter names a repo or is absent"));
        }
        if let Some(repo) = self.repo.as_ref().filter(|repo| repo.0.len() > SHORT_MAX_BYTES) {
            return Err(refused("repo", Some(repo.0.len().to_string()), "a repo filter is at most 200 bytes"));
        }
        Ok(())
    }
}

/// The model a source collection was built under, and so the one a query must
/// be embedded by. The address of the embedder is no part of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceModel {
    pub name: String,
    pub digest: String,
}

/// One chunk the index holds, as the index holds it: the repo it belongs to,
/// the path in that repo, the commit whose blob it was cut from, its 1-based
/// inclusive line range, and its text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceHit {
    pub repo: String,
    pub path: String,
    pub commit: String,
    pub line_start: u32,
    pub line_end: u32,
    /// Cosine similarity for a search of one text; the reciprocal-rank sum
    /// (k = 60) over the texts' lists for a search of several.
    pub score: f32,
    pub text: String,
}

/// The answer to a source search, nearest first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceHits {
    pub indexed_under: SourceModel,
    pub hits: Vec<SourceHit>,
}

/// The most rooms one chat search names.
pub const CHAT_ROOMS_MAX: usize = 16;

/// A chat search. The selectors compose as AND. `rooms` are any-of: a value
/// beginning `!` is a room id, `#` a canonical alias. `after_ms` and
/// `before_ms` (Unix milliseconds) keep the chunks whose span overlaps
/// [after, before]. `texts` (none to `SOURCE_TEXTS_MAX`) is the meaning match,
/// several fused as in a source search; with none the search is a listing:
/// chunks oldest first, at most `top_k`, `ChatHits.truncated` saying more
/// exist. Within one room the caller narrows with `after_ms` = the last hit's
/// `ts_end_ms + 1`; across rooms spans overlap and that loses chunks, so list
/// one room at a time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatQuery {
    pub texts: Vec<Line>,
    pub rooms: Vec<Short>,
    pub after_ms: Option<u64>,
    pub before_ms: Option<u64>,
    pub top_k: u32,
}

impl ChatQuery {
    /// The door. A refusal names the field.
    pub fn check(&self) -> Result<(), MindRefusal> {
        let refused = |field: &str, value: Option<String>, message: &str| MindRefusal::SelectionInvalid {
            field: field.into(),
            value,
            message: message.into(),
        };
        if self.texts.len() > SOURCE_TEXTS_MAX {
            return Err(refused("texts", Some(self.texts.len().to_string()), "a chat search takes 0 to 8 texts"));
        }
        if self.texts.iter().any(|text| text.0.trim().is_empty()) {
            return Err(refused("texts", None, "every text of a chat search says something"));
        }
        if let Some(too_long) = self.texts.iter().find(|text| text.0.len() > LINE_MAX_BYTES) {
            return Err(refused("texts", Some(too_long.0.len().to_string()), "every text of a chat search is at most 1000 bytes"));
        }
        if self.rooms.len() > CHAT_ROOMS_MAX {
            return Err(refused("rooms", Some(self.rooms.len().to_string()), "a chat search names at most 16 rooms"));
        }
        if let Some(too_long) = self.rooms.iter().find(|room| room.0.len() > SHORT_MAX_BYTES) {
            return Err(refused("rooms", Some(too_long.0.len().to_string()), "every room of a chat search is at most 200 bytes"));
        }
        if let Some(room) = self.rooms.iter().find(|room| !(room.0.starts_with('!') || room.0.starts_with('#')) || room.0.len() < 2) {
            return Err(refused("rooms", Some(room.0.clone()), "a room is a room id beginning `!` or a canonical alias beginning `#`"));
        }
        if let (Some(after), Some(before)) = (self.after_ms, self.before_ms)
            && before < after
        {
            return Err(refused("before_ms", Some(before.to_string()), "before_ms is not earlier than after_ms"));
        }
        if !(1..=SOURCE_TOP_K_MAX).contains(&self.top_k) {
            return Err(refused("top_k", Some(self.top_k.to_string()), "a chat search asks for 1 to 50 hits"));
        }
        Ok(())
    }
}

/// One message of a chunk, as the room held it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatMessage {
    pub event_id: String,
    /// The sender's Matrix id.
    pub sender: String,
    pub ts_ms: u64,
    pub body: String,
}

/// One chunk of consecutive messages in one room. Every citation is
/// required: only the room's alias may be absent, because a room may have
/// none. The span and the first and last ids are those of `messages` as
/// returned, after any trimming to the asked span.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChatHit {
    pub room_id: String,
    pub room_alias: Option<String>,
    pub first_event_id: String,
    pub last_event_id: String,
    pub ts_start_ms: u64,
    pub ts_end_ms: u64,
    /// Cosine similarity for one text, the reciprocal-rank sum for several,
    /// none in a listing.
    pub score: Option<f32>,
    pub messages: Vec<ChatMessage>,
}

/// The answer to a chat search: oldest first in a listing, nearest first with
/// texts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChatHits {
    pub indexed_under: SourceModel,
    /// A listing had more chunks than `top_k`.
    pub truncated: bool,
    pub hits: Vec<ChatHit>,
}

/// The most messages a chat window reaches to either side of its anchor.
pub const CHAT_WINDOW_MAX: u32 = 50;

/// The longest event id a chat window takes.
pub const EVENT_ID_MAX: usize = 200;

/// A chat window: the message `event_id` names and up to `before` messages
/// ahead of it and `after` behind it, in its room.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatWindowQuery {
    pub event_id: Short,
    pub before: u32,
    pub after: u32,
}

impl ChatWindowQuery {
    /// The door. A refusal names the field.
    pub fn check(&self) -> Result<(), MindRefusal> {
        let refused = |field: &str, value: String, message: &str| MindRefusal::SelectionInvalid { field: field.into(), value: Some(value), message: message.into() };
        if !self.event_id.0.starts_with('$') || self.event_id.0.len() > EVENT_ID_MAX {
            return Err(refused("event_id", self.event_id.0.clone(), "an event id begins `$` and is at most 200 bytes"));
        }
        for (field, count) in [("before", self.before), ("after", self.after)] {
            if count > CHAT_WINDOW_MAX {
                return Err(refused(field, count.to_string(), "a chat window reaches 0 to 50 messages to each side"));
            }
        }
        Ok(())
    }
}

/// The answer to a chat window: `messages` chronological with the anchor in
/// them once, all of `room_id`, each carrying the citations a hit's do.
/// `more_before` and `more_after` say messages exist beyond the cut.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChatWindow {
    pub room_id: String,
    pub room_alias: Option<String>,
    pub anchor_event_id: String,
    pub messages: Vec<ChatMessage>,
    pub more_before: bool,
    pub more_after: bool,
}

impl HuginnMindRequest {
    /// The envelope's `operation`.
    pub fn operation(&self) -> &'static str {
        match self {
            Self::Whoami => "whoami",
            Self::Admit(_) => "admit",
            Self::View { .. } => "view",
            Self::Query { .. } => "query",
            Self::PersonaGet { .. } => "persona_get",
            Self::PersonaPut { .. } => "persona_put",
            Self::SearchSources { .. } => "search_sources",
            Self::SearchChat { .. } => "search_chat",
            Self::ChatWindow { .. } => "chat_window",
            Self::StewardedActivity { .. } => "stewarded_activity",
            Self::RootsTouched { .. } => "roots_touched",
            Self::EscalateGoal { .. } => "escalate_goal",
            Self::NotifyFace { .. } => "notify_face",
            Self::PendingFaceNotices { .. } => "pending_face_notices",
            Self::AckFaceNotices { .. } => "ack_face_notices",
            Self::RegisterSelf { .. } => "register_self",
            Self::UnregisterSelf { .. } => "unregister_self",
            Self::ListSelfSessions { .. } => "list_self_sessions",
        }
    }

    /// Whether the persona door answers this request. The persona door is the
    /// daemon's second listener, the only one a Persona's uid can reach: it
    /// serves the mind's reads and her own persona document, and refuses
    /// every write to the mind (`MindRefusal::NotThisDoor`). The match has no
    /// wildcard, so a new request does not compile until it is classified
    /// here.
    pub fn reaches_persona_door(&self) -> bool {
        match self {
            Self::Whoami
            | Self::View { .. }
            | Self::Query { .. }
            | Self::PersonaGet { .. }
            | Self::PersonaPut { .. }
            | Self::SearchSources { .. }
            | Self::SearchChat { .. }
            | Self::ChatWindow { .. }
            | Self::StewardedActivity { .. }
            | Self::RootsTouched { .. }
            | Self::EscalateGoal { .. }
            | Self::PendingFaceNotices { .. }
            | Self::AckFaceNotices { .. }
            | Self::ListSelfSessions { .. } => true,
            Self::Admit(_)
            | Self::NotifyFace { .. }
            | Self::RegisterSelf { .. }
            | Self::UnregisterSelf { .. } => false,
        }
    }

    /// The instance the request declares; `Whoami` declares none.
    pub fn instance(&self) -> Option<&Slug> {
        match self {
            Self::Whoami => None,
            Self::Admit(batch) => Some(&batch.instance),
            Self::View { instance, .. }
            | Self::Query { instance, .. }
            | Self::PersonaGet { instance }
            | Self::PersonaPut { instance, .. }
            | Self::SearchSources { instance, .. }
            | Self::SearchChat { instance, .. }
            | Self::ChatWindow { instance, .. }
            | Self::StewardedActivity { instance, .. }
            | Self::RootsTouched { instance }
            | Self::EscalateGoal { instance, .. }
            | Self::NotifyFace { instance, .. }
            | Self::PendingFaceNotices { instance }
            | Self::AckFaceNotices { instance, .. }
            | Self::RegisterSelf { instance, .. }
            | Self::UnregisterSelf { instance, .. }
            | Self::ListSelfSessions { instance } => Some(instance),
        }
    }
}

/// Every answer a mind gives. A refusal is data in the response, never a
/// transport failure: the read side carries `Refused`, the write side carries
/// the outcome's own `Refused`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum HuginnMindResponse {
    Whoami(MindStatus),
    Admit(PipelineAdmissionOutcome),
    View(Option<Box<PipelineDocumentView>>),
    Query(PipelineSelectionPage),
    Refused(MindRefusal),
    Persona(Option<PersonaStateView>),
    PersonaPut(PersonaPutOutcome),
    Sources(SourceHits),
    Chat(ChatHits),
    ChatWindow(ChatWindow),
    Activity(RepoActivity),
    RootsTouched(Vec<RootTouched>),
    NotifyFace(NotifyFaceOutcome),
    FaceNotices(Vec<FaceNotice>),
    AckFaceNotices(AckFaceNoticesOutcome),
    RegisterSelf(RegisterSelfOutcome),
    UnregisterSelf(UnregisterSelfOutcome),
    SelfSessions(Vec<SelfSession>),
    SelfSessionSummaries(Vec<SelfSessionSummary>),
    /// The answer did not fit one send and is being held for the client to
    /// fetch. Nothing in a mind produces this: the daemon's serve module does,
    /// in place of an answer, and the answer it stands for is the named
    /// MessagePack of the `HuginnMindResponse` the mind gave.
    Deferred(DeferredAnswer),
}

/// Where the body of an answer that did not fit one send can be fetched: the
/// reference's own manifest, whose `contentHash` is the SHA-256 of the answer's
/// encoded bytes and whose chunks are asked for, one at a time, on the session
/// this arrived on. Row-level facts come from asking again with a header
/// projection; there is no summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeferredAnswer {
    #[schemars(schema_with = "manifest_array")]
    pub manifest: CultMeshCdnArtifactManifest,
}

impl HuginnMindResponse {
    /// The envelope's `status`, in the C# reference's vocabulary: `rejected`
    /// exactly for a refusal, `accepted` otherwise. `Conflict` and
    /// `AlreadyAdmitted` are answers about the mind, not refusals of the
    /// request. A `Deferred` is nominally `accepted`; the daemon sets the
    /// envelope of a deferred answer to the status of the answer it stands for.
    pub fn status(&self) -> &'static str {
        match self {
            Self::Refused(_)
            | Self::Admit(PipelineAdmissionOutcome::Refused(_))
            | Self::PersonaPut(PersonaPutOutcome::Refused(_))
            | Self::NotifyFace(NotifyFaceOutcome::Refused(_))
            | Self::AckFaceNotices(AckFaceNoticesOutcome::Refused(_))
            | Self::RegisterSelf(RegisterSelfOutcome::Refused(_))
            | Self::UnregisterSelf(UnregisterSelfOutcome::Refused(_)) => "rejected",
            _ => "accepted",
        }
    }
}

/// How far the semantic index has caught up with the mind. The mind decides
/// none of it: the daemon's index worker reports it, in memory, and a restart
/// recomputes it. `pending` counts documents not yet known to be in the index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum IndexStatus {
    /// The worker has not yet compared the mind with the collection.
    Reconciling { pending: u32 },
    /// Every indexable document is in the collection.
    Current,
    /// Reconciled, and indexing what is still pending.
    Behind { pending: u32 },
    /// The last attempt failed (the embedder or the vector store is
    /// unreachable, or refused); it is retried with a backoff and nothing is
    /// dropped. `attempts` counts consecutive failures.
    Failing { pending: u32, attempts: u32, error: String },
    /// The collection belongs to another writer. The worker never recreates
    /// it; it re-reads it on the same backoff.
    Refused { pending: u32, attempts: u32, reason: String },
}

/// What a mind says about itself: the typed state a dashboard projects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MindStatus {
    pub instance: Slug,
    pub schema_epoch: String,
    /// Pipeline documents in the image; the epoch record and the receipts are
    /// not documents and are not counted here.
    pub documents: u32,
    pub receipts: u32,
    pub index: IndexStatus,
    /// The persona door as `PersonaGet` would find it.
    pub persona: PersonaStatus,
}

/// What the persona door holds, in the one vocabulary the door itself answers
/// in: nothing yet, a document with this `updatedAt`, or a stored document the
/// door cannot read (`PersonaGet` and every put answer `Unavailable`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum PersonaStatus {
    Absent,
    Stored { updated_at: String },
    Unreadable,
}

impl<S: MindStore> Mind<S> {
    /// `whoami`, derived from the image every time it is asked, and from the
    /// index status the caller holds: the mind stores neither.
    pub fn status(&self, index: IndexStatus) -> MindStatus {
        let count = |type_id: &str| self.envelopes.get(type_id).map_or(0, |keyed| keyed.len() as u32);
        let receipts = count(HuginnCommitReceipt::TYPE);
        let documents = PipelineKind::ALL.iter().map(|kind| count(kind.type_id())).sum();
        MindStatus {
            instance: self.instance().clone(),
            schema_epoch: PIPELINE_SCHEMA_EPOCH.to_string(),
            documents,
            receipts,
            index,
            persona: match self.persona() {
                Ok(None) => PersonaStatus::Absent,
                Ok(Some(view)) => PersonaStatus::Stored { updated_at: view.updated_at },
                Err(_) => PersonaStatus::Unreadable,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::PipelinePageItems;
    use crate::fixtures::{CAMPAIGN, INSTANCE, OTHER_INSTANCE, instance, provenance, r, seeded, slug};
    use crate::receipt::Faculty;

    fn requests() -> Vec<HuginnMindRequest> {
        let batch = PipelineAdmissionBatch {
            instance: slug(INSTANCE),
            provenance: provenance(Faculty::Hands),
            documents: vec![instance(INSTANCE)],
        };
        vec![
            HuginnMindRequest::Whoami,
            HuginnMindRequest::Admit(batch),
            HuginnMindRequest::View { instance: slug(INSTANCE), id: r(PipelineKind::Campaign, CAMPAIGN) },
            HuginnMindRequest::Query { instance: slug(OTHER_INSTANCE), selection: Selection::default(), semantic: None },
            HuginnMindRequest::PersonaGet { instance: slug(INSTANCE) },
            HuginnMindRequest::PersonaPut {
                instance: slug(INSTANCE),
                provenance: provenance(Faculty::Hands),
                state: serde_json::json!({ "updatedAt": "2026-10-10T10:00:00Z", "n": [1, 2.5, null, "x"] }),
                expected_updated_at: Some("2026-10-10T09:00:00Z".into()),
            },
            HuginnMindRequest::SearchSources {
                instance: slug(INSTANCE),
                query: SourceQuery { text: Line("reconcile".into()), texts: vec![], top_k: 5, repo: Some(Short("Huginn".into())), front: true },
            },
            HuginnMindRequest::SearchSources {
                instance: slug(INSTANCE),
                query: SourceQuery { text: Line::default(), texts: vec![Line("reconcile".into()), Line("fuse".into())], top_k: 5, repo: None, front: false },
            },
            HuginnMindRequest::SearchChat {
                instance: slug(INSTANCE),
                query: ChatQuery { texts: vec![Line("release".into())], rooms: vec![Short("#swarm:gamecult.org".into())], after_ms: Some(1), before_ms: None, top_k: 5 },
            },
            HuginnMindRequest::ChatWindow { instance: slug(INSTANCE), query: ChatWindowQuery { event_id: Short("$a".into()), before: 5, after: 0 } },
            HuginnMindRequest::RootsTouched { instance: slug(INSTANCE) },
            HuginnMindRequest::EscalateGoal {
                instance: slug(INSTANCE),
                provenance: provenance(Faculty::Member),
                campaign: slug(CAMPAIGN),
                label: Label("esc-1".into()),
                repo: OrgRepo("GameCult/Huginn".into()),
                item: Line("Investigate lock stall.".into()),
                why_it_can_wait: Line("Next Self run.".into()),
                origin: Some(MemoryOrigin::Room {
                    rooms: Short("#swarm:gamecult.org".into()),
                    heard_from: vec![Short("@alice:gamecult.org".into())],
                }),
                owner: Some(slug(OTHER_INSTANCE)),
            },
            HuginnMindRequest::NotifyFace {
                instance: slug(INSTANCE),
                provenance: provenance(Faculty::SelfFaculty),
                id: Label("fn-1".into()),
                room: Some(Short("#swarm:gamecult.org".into())),
                answers: vec![r(PipelineKind::FollowUp, &format!("{CAMPAIGN}:follow_up:esc-1"))],
                text: Para("Fixed the lock stall.".into()),
            },
            HuginnMindRequest::PendingFaceNotices { instance: slug(INSTANCE) },
            HuginnMindRequest::AckFaceNotices {
                instance: slug(INSTANCE),
                provenance: provenance(Faculty::Member),
                ids: vec![Label("fn-1".into())],
            },
            HuginnMindRequest::RegisterSelf {
                instance: slug(INSTANCE),
                provenance: provenance(Faculty::SelfFaculty),
                label: Label("self-dev".into()),
                conversation_id: Short("conv-123".into()),
                rooms: vec![Short("#swarm:gamecult.org".into())],
                repos: vec![OrgRepo("GameCult/Huginn".into())],
                is_default: true,
            },
            HuginnMindRequest::UnregisterSelf {
                instance: slug(INSTANCE),
                provenance: provenance(Faculty::SelfFaculty),
                label: Label("self-dev".into()),
            },
            HuginnMindRequest::ListSelfSessions { instance: slug(INSTANCE) },
        ]
    }

    fn responses() -> Vec<HuginnMindResponse> {
        let one_row = seeded().query(&Selection { limit: Some(1), ..Selection::default() }).unwrap().items;
        let refusal = MindRefusal::ForeignInstance { declared: OTHER_INSTANCE.into(), mind: INSTANCE.into() };
        vec![
            HuginnMindResponse::Whoami(seeded().status(IndexStatus::Current)),
            HuginnMindResponse::Admit(PipelineAdmissionOutcome::AlreadyAdmitted { receipt_id: "r1".into() }),
            HuginnMindResponse::Admit(PipelineAdmissionOutcome::Conflict { identities: vec![] }),
            HuginnMindResponse::Admit(PipelineAdmissionOutcome::Refused(refusal.clone())),
            HuginnMindResponse::View(None),
            HuginnMindResponse::Query(PipelineSelectionPage {
                matched: 0,
                as_of: 1,
                next: None,
                items: PipelinePageItems::Headers(vec![]),
                edges: None,
                scores: None,
            }),
            HuginnMindResponse::Query(PipelineSelectionPage {
                matched: 1,
                as_of: 1,
                next: None,
                items: one_row,
                edges: None,
                scores: Some(vec![0.5]),
            }),
            HuginnMindResponse::Refused(refusal),
            HuginnMindResponse::Refused(MindRefusal::NotThisDoor),
            HuginnMindResponse::Persona(None),
            HuginnMindResponse::Persona(Some(PersonaStateView {
                value: serde_json::json!({ "personaId": INSTANCE }),
                updated_at: "2026-10-10T10:00:00Z".into(),
                receipt_id: "mind-commit-1".into(),
            })),
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Committed { receipt_id: "mind-commit-2".into() }),
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Refused(MindRefusal::PersonaNotCanonical)),
            HuginnMindResponse::Sources(SourceHits {
                indexed_under: SourceModel { name: "m".into(), digest: "d".into() },
                hits: vec![SourceHit {
                    repo: "Huginn".into(),
                    path: "a.rs".into(),
                    commit: "abc".into(),
                    line_start: 1,
                    line_end: 2,
                    score: 0.5,
                    text: "x".into(),
                }],
            }),
            HuginnMindResponse::Chat(ChatHits {
                indexed_under: SourceModel { name: "m".into(), digest: "d".into() },
                truncated: false,
                hits: vec![ChatHit {
                    room_id: "!r:gamecult.org".into(),
                    room_alias: None,
                    first_event_id: "$a".into(),
                    last_event_id: "$a".into(),
                    ts_start_ms: 1,
                    ts_end_ms: 1,
                    score: None,
                    messages: vec![ChatMessage { event_id: "$a".into(), sender: "@x:gamecult.org".into(), ts_ms: 1, body: "hi".into() }],
                }],
            }),
            HuginnMindResponse::ChatWindow(ChatWindow {
                room_id: "!r:gamecult.org".into(),
                room_alias: Some("#swarm:gamecult.org".into()),
                anchor_event_id: "$a".into(),
                messages: vec![ChatMessage { event_id: "$a".into(), sender: "@x:gamecult.org".into(), ts_ms: 1, body: "hi".into() }],
                more_before: false,
                more_after: true,
            }),
            HuginnMindResponse::RootsTouched(seeded().roots_touched().unwrap()),
            HuginnMindResponse::NotifyFace(NotifyFaceOutcome::Queued {
                id: Label("fn-1".into()),
                target: crate::face_notice::FaceNoticeTarget::Room {
                    room: Short("#swarm:gamecult.org".into()),
                    heard_from: vec![],
                },
                receipt_id: "mind-commit-3".into(),
            }),
            HuginnMindResponse::NotifyFace(NotifyFaceOutcome::Queued {
                id: Label("fn-internal".into()),
                target: crate::face_notice::FaceNoticeTarget::Internal,
                receipt_id: "mind-commit-3b".into(),
            }),
            HuginnMindResponse::NotifyFace(NotifyFaceOutcome::AlreadyQueued {
                id: Label("fn-1".into()),
                target: crate::face_notice::FaceNoticeTarget::Room {
                    room: Short("#swarm:gamecult.org".into()),
                    heard_from: vec![],
                },
                status: crate::face_notice::FaceNoticeStatus::Pending,
            }),
            HuginnMindResponse::NotifyFace(NotifyFaceOutcome::Refused(MindRefusal::MissingIdentity)),
            HuginnMindResponse::FaceNotices(vec![
                FaceNotice {
                    id: Label("fn-1".into()),
                    target: crate::face_notice::FaceNoticeTarget::Direct {
                        room: Short("!dm:gamecult.org".into()),
                        with: vec![Short("@alice:gamecult.org".into())],
                    },
                    answers: vec![],
                    text: Para("Done.".into()),
                    status: crate::face_notice::FaceNoticeStatus::Pending,
                    created_at: "2026-10-10T10:00:00Z".into(),
                    created_at_ms: 1_791_626_400_000,
                    sender_agent: Short("self".into()),
                    sender_session: Short("s1".into()),
                    acked_at: None,
                },
                FaceNotice {
                    id: Label("fn-internal".into()),
                    target: crate::face_notice::FaceNoticeTarget::Internal,
                    answers: vec![],
                    text: Para("Private Self->Face note.".into()),
                    status: crate::face_notice::FaceNoticeStatus::Pending,
                    created_at: "2026-10-10T10:00:01Z".into(),
                    created_at_ms: 1_791_626_401_000,
                    sender_agent: Short("self".into()),
                    sender_session: Short("s1".into()),
                    acked_at: None,
                },
            ]),
            HuginnMindResponse::AckFaceNotices(AckFaceNoticesOutcome::Acked {
                acked: 1,
                already_acked: 0,
                receipt_id: Some("mind-commit-4".into()),
            }),
            HuginnMindResponse::AckFaceNotices(AckFaceNoticesOutcome::Refused(MindRefusal::MissingIdentity)),
            HuginnMindResponse::RegisterSelf(RegisterSelfOutcome::Registered {
                session: SelfSession {
                    label: Label("self-dev".into()),
                    conversation_id: Short("conv-123".into()),
                    rooms: vec![Short("#swarm:gamecult.org".into())],
                    repos: vec![OrgRepo("GameCult/Huginn".into())],
                    is_default: true,
                    active: true,
                    updated_at: "2026-10-10T10:00:00Z".into(),
                    updated_at_ms: 1_791_626_400_000,
                    updated_by_agent: Short("self".into()),
                    updated_by_session: Short("s1".into()),
                },
                cleared_default: Some(Label("old-default".into())),
                receipt_id: "mind-commit-5".into(),
            }),
            HuginnMindResponse::RegisterSelf(RegisterSelfOutcome::Refused(MindRefusal::MissingIdentity)),
            HuginnMindResponse::UnregisterSelf(UnregisterSelfOutcome::Unregistered {
                label: Label("self-dev".into()),
                receipt_id: "mind-commit-6".into(),
            }),
            HuginnMindResponse::UnregisterSelf(UnregisterSelfOutcome::AlreadyInactive {
                label: Label("self-dev".into()),
            }),
            HuginnMindResponse::UnregisterSelf(UnregisterSelfOutcome::Refused(MindRefusal::MissingIdentity)),
            HuginnMindResponse::SelfSessions(vec![SelfSession {
                label: Label("self-dev".into()),
                conversation_id: Short("conv-123".into()),
                rooms: vec![],
                repos: vec![],
                is_default: false,
                active: true,
                updated_at: "2026-10-10T10:00:00Z".into(),
                updated_at_ms: 1_791_626_400_000,
                updated_by_agent: Short("self".into()),
                updated_by_session: Short("s1".into()),
            }]),
            HuginnMindResponse::SelfSessionSummaries(vec![SelfSessionSummary {
                label: Label("self-dev".into()),
                rooms: vec![Short("#swarm:gamecult.org".into())],
                repos: vec![OrgRepo("GameCult/Huginn".into())],
                is_default: true,
                updated_at: "2026-10-10T10:00:00Z".into(),
            }]),
            HuginnMindResponse::Deferred(DeferredAnswer {
                manifest: cultnet_rs::pack_content("huginn.mind_response", "package", "", "", "", b"body", 4)
                    .unwrap()
                    .0,
            }),
        ]
    }

    /// The vocabulary is the mind's methods, the declared instance is on every
    /// request that names a mind, and the envelope's status is derived from
    /// the response rather than chosen by whoever sends it.
    #[test]
    fn the_wire_vocabulary_is_the_minds_methods_and_status_is_derived_from_the_response() {
        let names: Vec<&str> = requests().iter().map(|request| request.operation()).collect();
        assert_eq!(
            names,
            [
                "whoami",
                "admit",
                "view",
                "query",
                "persona_get",
                "persona_put",
                "search_sources",
                "search_sources",
                "search_chat",
                "chat_window",
                "roots_touched",
                "escalate_goal",
                "notify_face",
                "pending_face_notices",
                "ack_face_notices",
                "register_self",
                "unregister_self",
                "list_self_sessions",
            ]
        );
        for request in requests() {
            assert_eq!(
                request.reaches_persona_door(),
                !matches!(
                    request,
                    HuginnMindRequest::Admit(_)
                        | HuginnMindRequest::NotifyFace { .. }
                        | HuginnMindRequest::RegisterSelf { .. }
                        | HuginnMindRequest::UnregisterSelf { .. }
                ),
                "{request:?}"
            );
            let declared = request.instance().is_none();
            assert_eq!(declared, matches!(request, HuginnMindRequest::Whoami), "{request:?}");
            let bytes = rmp_serde::to_vec_named(&request).unwrap();
            assert_eq!(rmp_serde::from_slice::<HuginnMindRequest>(&bytes).unwrap(), request);
        }
        let escalate_no_origin = HuginnMindRequest::EscalateGoal {
            instance: slug(INSTANCE),
            provenance: provenance(Faculty::Member),
            campaign: slug(CAMPAIGN),
            label: Label("esc-2".into()),
            repo: OrgRepo("GameCult/Huginn".into()),
            item: Line("Follow up.".into()),
            why_it_can_wait: Line("Next run.".into()),
            origin: None,
            owner: None,
        };
        let bytes = rmp_serde::to_vec_named(&escalate_no_origin).unwrap();
        assert_eq!(rmp_serde::from_slice::<HuginnMindRequest>(&bytes).unwrap(), escalate_no_origin);

        // Old-client EscalateGoal encoded without `owner` decodes cleanly as `owner: None`.
        #[derive(Serialize)]
        struct LegacyEscalateGoal {
            instance: Slug,
            provenance: PipelineProvenance,
            campaign: Slug,
            label: Label,
            repo: OrgRepo,
            item: Line,
            why_it_can_wait: Line,
            origin: Option<MemoryOrigin>,
        }
        #[derive(Serialize)]
        enum LegacyRequest {
            EscalateGoal(LegacyEscalateGoal),
        }
        let legacy_bytes = rmp_serde::to_vec_named(&LegacyRequest::EscalateGoal(LegacyEscalateGoal {
            instance: slug(INSTANCE),
            provenance: provenance(Faculty::Member),
            campaign: slug(CAMPAIGN),
            label: Label("esc-legacy".into()),
            repo: OrgRepo("GameCult/Huginn".into()),
            item: Line("Legacy.".into()),
            why_it_can_wait: Line("Wait.".into()),
            origin: None,
        }))
        .unwrap();
        let decoded_legacy = rmp_serde::from_slice::<HuginnMindRequest>(&legacy_bytes).unwrap();
        assert!(matches!(decoded_legacy, HuginnMindRequest::EscalateGoal { owner: None, .. }));
        assert_eq!(
            requests()[3].instance(),
            Some(&slug(OTHER_INSTANCE)),
            "the request's instance is the one it declares, not the mind's"
        );

        for response in responses() {
            let rejected = matches!(
                response,
                HuginnMindResponse::Refused(_)
                    | HuginnMindResponse::Admit(PipelineAdmissionOutcome::Refused(_))
                    | HuginnMindResponse::PersonaPut(PersonaPutOutcome::Refused(_))
                    | HuginnMindResponse::NotifyFace(NotifyFaceOutcome::Refused(_))
                    | HuginnMindResponse::AckFaceNotices(AckFaceNoticesOutcome::Refused(_))
                    | HuginnMindResponse::RegisterSelf(RegisterSelfOutcome::Refused(_))
                    | HuginnMindResponse::UnregisterSelf(UnregisterSelfOutcome::Refused(_))
            );
            assert_eq!(response.status(), if rejected { "rejected" } else { "accepted" }, "{response:?}");
            let bytes = rmp_serde::to_vec_named(&response).unwrap();
            assert_eq!(rmp_serde::from_slice::<HuginnMindResponse>(&bytes).unwrap(), response);
        }
    }

    /// A source search is refused before any index is asked when it says
    /// nothing, asks for no hits or more than the cap, or names a blank repo.
    #[test]
    fn a_source_query_without_text_or_within_one_to_fifty_hits_is_refused_by_field() {
        let query = |text: &str, top_k: u32, repo: Option<&str>| SourceQuery {
            text: Line(text.into()),
            texts: vec![],
            top_k,
            repo: repo.map(|repo| Short(repo.into())),
            front: false,
        };
        let field = |query: SourceQuery| match query.check() {
            Err(MindRefusal::SelectionInvalid { field, .. }) => field,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert_eq!(query("x", 1, None).check(), Ok(()));
        assert_eq!(query("x", SOURCE_TOP_K_MAX, Some("Huginn")).check(), Ok(()));
        assert_eq!(field(query("  ", 5, None)), "text");
        let many = |texts: &[&str]| SourceQuery { text: Line::default(), texts: texts.iter().map(|text| Line((*text).into())).collect(), ..query("", 5, None) };
        assert_eq!(many(&["a", "b"]).check(), Ok(()));
        assert_eq!(many(&["a"; SOURCE_TEXTS_MAX]).check(), Ok(()));
        assert_eq!(field(query("", 5, None)), "texts", "neither text nor texts");
        assert_eq!(field(many(&[])), "texts");
        assert_eq!(field(SourceQuery { text: Line("x".into()), ..many(&["a"]) }), "texts", "both");
        assert_eq!(field(many(&["a", " "])), "texts", "a blank entry");
        match many(&["a"; SOURCE_TEXTS_MAX + 1]).check() {
            Err(MindRefusal::SelectionInvalid { field, value, .. }) => assert_eq!((field.as_str(), value.as_deref()), ("texts", Some("9"))),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(field(query("x", 0, None)), "top_k");
        assert_eq!(field(query("x", SOURCE_TOP_K_MAX + 1, None)), "top_k");
        assert_eq!(field(query("x", 5, Some(" "))), "repo");
    }

    /// An old client's search has no `front`: it decodes as the whole-index
    /// search it asked for.
    #[test]
    fn a_source_query_encoded_without_front_decodes_as_false() {
        #[derive(Serialize)]
        struct OldQuery {
            text: Line,
            top_k: u32,
            repo: Option<Short>,
        }
        let old = OldQuery { text: Line("x".into()), top_k: 3, repo: None };
        let bytes = rmp_serde::to_vec_named(&old).unwrap();
        assert!(!rmp_serde::from_slice::<SourceQuery>(&bytes).unwrap().front);
    }

    /// An old client's search has `text` and no `texts`: it decodes as the one
    /// text it sent, and passes the door.
    #[test]
    fn a_source_query_encoded_without_texts_decodes_as_its_one_text() {
        #[derive(Serialize)]
        struct OldQuery {
            text: Line,
            top_k: u32,
            repo: Option<Short>,
            front: bool,
        }
        let old = OldQuery { text: Line("x".into()), top_k: 3, repo: None, front: false };
        let bytes = rmp_serde::to_vec_named(&old).unwrap();
        let query = rmp_serde::from_slice::<SourceQuery>(&bytes).unwrap();
        assert_eq!((query.text.0.as_str(), query.texts.len(), query.check()), ("x", 0, Ok(())));
    }

    /// A new client reads an old daemon's page: the five fields it had, no
    /// `scores`. This is what keeps rollback by flip safe.
    #[test]
    fn a_page_encoded_without_scores_decodes_with_none() {
        #[derive(Serialize)]
        struct OldPage {
            matched: u32,
            as_of: u64,
            next: Option<String>,
            items: PipelinePageItems,
            edges: Option<Vec<crate::query::PipelineEdge>>,
        }
        let old = OldPage { matched: 0, as_of: 7, next: None, items: PipelinePageItems::Headers(vec![]), edges: None };
        let bytes = rmp_serde::to_vec_named(&old).unwrap();
        let page = rmp_serde::from_slice::<PipelineSelectionPage>(&bytes).unwrap();
        assert_eq!((page.matched, page.as_of, page.scores), (0, 7, None));
    }

    /// A chat search is refused by field at the door, and the published
    /// response marks every citation required.
    #[test]
    fn a_chat_query_is_refused_by_field_and_a_hit_cites_room_ids_and_times() {
        let ok = ChatQuery { texts: vec![], rooms: vec![Short("!a:b".into()), Short("#c:b".into())], after_ms: Some(1), before_ms: Some(1), top_k: 50 };
        assert!(ok.check().is_ok());
        let field = |query: ChatQuery| match query.check() {
            Err(MindRefusal::SelectionInvalid { field, .. }) => field,
            other => panic!("{other:?}"),
        };
        assert_eq!(field(ChatQuery { rooms: vec![Short("swarm".into())], ..ok.clone() }), "rooms");
        assert_eq!(field(ChatQuery { rooms: vec![Short("#".into())], ..ok.clone() }), "rooms");
        assert_eq!(field(ChatQuery { before_ms: Some(0), ..ok.clone() }), "before_ms");
        assert_eq!(field(ChatQuery { top_k: 0, ..ok.clone() }), "top_k");
        assert_eq!(field(ChatQuery { top_k: 51, ..ok.clone() }), "top_k");
        assert_eq!(field(ChatQuery { texts: vec![Line(" ".into())], ..ok.clone() }), "texts");
        assert_eq!(field(ChatQuery { texts: vec![Line("x".into()); 9], ..ok.clone() }), "texts");
        assert_eq!(field(ChatQuery { rooms: vec![Short("!a:b".into()); 17], ..ok }), "rooms");
        let response = serde_json::to_value(schemars::schema_for!(HuginnMindResponse)).unwrap();
        let required: Vec<&str> = response["$defs"]["ChatHit"]["required"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        for field in ["room_id", "first_event_id", "last_event_id", "ts_start_ms", "ts_end_ms", "messages"] {
            assert!(required.contains(&field), "{field} must be required");
        }
        let message: Vec<&str> = response["$defs"]["ChatMessage"]["required"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(message, ["event_id", "sender", "ts_ms", "body"]);
    }

    /// A chat window is refused by field at the door.
    #[test]
    fn a_chat_window_query_is_refused_by_field() {
        let ok = ChatWindowQuery { event_id: Short("$a".into()), before: 50, after: 0 };
        assert!(ok.check().is_ok());
        let field = |query: ChatWindowQuery| match query.check() {
            Err(MindRefusal::SelectionInvalid { field, .. }) => field,
            other => panic!("{other:?}"),
        };
        assert_eq!(field(ChatWindowQuery { before: 51, ..ok.clone() }), "before");
        assert_eq!(field(ChatWindowQuery { after: 51, ..ok.clone() }), "after");
        assert_eq!(field(ChatWindowQuery { event_id: Short("a".into()), ..ok.clone() }), "event_id");
        assert_eq!(field(ChatWindowQuery { event_id: Short(format!("${}", "a".repeat(200))), ..ok.clone() }), "event_id");
        assert!(ChatWindowQuery { event_id: Short(format!("${}", "a".repeat(199))), ..ok }.check().is_ok());
        let response = serde_json::to_value(schemars::schema_for!(HuginnMindResponse)).unwrap();
        let required: Vec<&str> = response["$defs"]["ChatWindow"]["required"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        for field in ["room_id", "anchor_event_id", "messages", "more_before", "more_after"] {
            assert!(required.contains(&field), "{field} must be required");
        }
    }

    /// The two files the catalog publishes are the derivation of the two
    /// types, byte for byte.
    #[test]
    fn published_wire_schemas_match_derivation() {
        let request = serde_json::to_string_pretty(&schemars::schema_for!(HuginnMindRequest)).unwrap();
        let response = serde_json::to_string_pretty(&schemars::schema_for!(HuginnMindResponse)).unwrap();
        assert_eq!(MIND_REQUEST_SCHEMA_JSON.replace("\r\n", "\n"), request);
        assert_eq!(MIND_RESPONSE_SCHEMA_JSON.replace("\r\n", "\n"), response);
        // The selection is CultLib's, referenced by the `$id` it publishes and
        // not copied into this schema.
        let selection = "https://github.com/GameCult/CultLib/contracts/cultnet/cultnet.selection.schema.json";
        assert!(request.contains(&format!("\"$ref\": \"{selection}\"")));
        assert!(!request.contains("\"cursor\""), "no second copy of the selection's shape");
    }

    /// The desk's two published files are the derivation of its two types, byte for byte, and
    /// the catalog index lists both as wire messages beside the mind's.
    #[test]
    fn published_desk_schemas_match_derivation() {
        use crate::desk_wire::{DESK_REQUEST_SCHEMA, DESK_REQUEST_SCHEMA_JSON, DESK_RESPONSE_SCHEMA, DESK_RESPONSE_SCHEMA_JSON, DeskRequest, DeskResponse};
        let request = serde_json::to_string_pretty(&schemars::schema_for!(DeskRequest)).unwrap();
        let response = serde_json::to_string_pretty(&schemars::schema_for!(DeskResponse)).unwrap();
        assert_eq!(DESK_REQUEST_SCHEMA_JSON.replace("\r\n", "\n"), request);
        assert_eq!(DESK_RESPONSE_SCHEMA_JSON.replace("\r\n", "\n"), response);
        // The deciders bound is in the published schema, not only in the decoder.
        assert!(request.contains("\"maxItems\": 64") && request.contains("\"uniqueItems\": true") && request.contains("\"minItems\": 1"), "deciders bound");
        let index: serde_json::Value = serde_json::from_str(include_str!("../../../schemas/cultnet/index.json")).unwrap();
        for (id, title) in [(DESK_REQUEST_SCHEMA, "Huginn desk request"), (DESK_RESPONSE_SCHEMA, "Huginn desk response")] {
            let rows: Vec<_> = index["schemas"].as_array().unwrap().iter().filter(|row| row["schemaId"] == id).collect();
            assert_eq!(rows.len(), 1, "{id}");
            let row = rows[0];
            assert_eq!(
                (row["kind"].as_str(), row["schemaVersion"].as_str(), row["title"].as_str(), row["path"].as_str(), row["wireContracts"][0].as_str()),
                (Some("wire_message"), Some(id), Some(title), Some(format!("{id}.schema.json").as_str()), Some("cultnet.schema.v0"))
            );
        }
    }

    /// Serialized `DeskResponse` wire payloads containing `null` on all 13 nullable fields
    /// must validate strictly against the published `huginn.desk_response.v1.schema.json`.
    #[test]
    fn published_desk_response_schema_validates_nullable_wire_payloads() {
        use crate::desk_wire::{
            AnswerSchema, CardSchema, CardStatus, DESK_RESPONSE_SCHEMA_JSON, DeskResponse, EntrySchema, ForkCard,
            ForkDeskAnswer, ForkEntry, ForkList, ForkOption, ForkRecord, ListSchema, RecordSchema,
        };
        use eureka_pipeline::DeskAuthority;
        let schema: serde_json::Value = serde_json::from_str(DESK_RESPONSE_SCHEMA_JSON).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        let sample = DeskResponse::Forks {
            as_of: 1,
            list: ForkList {
                schema_version: ListSchema::V0,
                mind: "eureka".into(),
                stamp: "1".into(),
                open_count: 1,
                recorded_count: 0,
                forks: vec![ForkEntry {
                    schema_version: EntrySchema::V0,
                    card: ForkCard {
                        schema_version: CardSchema::V0,
                        fork_id: "c:question:q1".into(),
                        title: "Title".into(),
                        context: "Ctx".into(),
                        options: vec![ForkOption { id: "A".into(), text: "Opt A".into() }],
                        recommendation: "A".into(),
                        depends: vec![],
                        leans: None,
                        flag: None,
                        raised_in: None,
                        raised_at: None,
                        deciders: vec![],
                        decider_count: 1,
                        status: CardStatus::Open,
                        ruling: None,
                        ruled_from: vec![],
                        order: 0,
                        options_hash: "sha256:00".into(),
                    },
                    record: ForkRecord {
                        schema_version: RecordSchema::V0,
                        fork_id: "c:question:q1".into(),
                        options_hash: "sha256:00".into(),
                        counted_answer_id: None,
                        answerer_count: 1,
                        answers: vec![ForkDeskAnswer {
                            schema_version: AnswerSchema::V0,
                            answer_id: "n1".into(),
                            fork_id: "c:question:q1".into(),
                            outcome: "Counted".into(),
                            of: None,
                            retracts: None,
                            code: None,
                            options_hash: "sha256:00".into(),
                            choice: None,
                            note: None,
                            answered_at: "2026-11-10T12:00:00Z".into(),
                            received_at: "2026-11-10T12:00:00Z".into(),
                            claim_in_future: false,
                            answerer: None,
                            authority: DeskAuthority::Member,
                            request_id: "00000000-0000-4000-8000-000000000001".into(),
                        }],
                    },
                }],
                next_cursor: None,
            },
        };
        let wire_value = serde_json::to_value(&sample).unwrap();
        let errors: Vec<String> = validator.iter_errors(&wire_value).map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "nullable DeskResponse must satisfy published schema: {errors:?}");
    }

    /// Serialized `DeskRequest` wire payloads containing `null` on all 6 nullable fields
    /// must validate strictly against the published `huginn.desk_request.v1.schema.json`.
    #[test]
    fn published_desk_request_schema_validates_nullable_wire_payloads() {
        use crate::desk_wire::{
            DESK_REQUEST_SCHEMA_JSON, DeskRequest, ForkAnswer, ForkAnswerRequest, ForkLimit, RequestSchema,
        };
        use eureka_pipeline::{AccountId, DeskAuthority, Slug};
        let schema: serde_json::Value = serde_json::from_str(DESK_REQUEST_SCHEMA_JSON).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        let acct = AccountId("00000000-0000-4000-8000-000000000001".into());
        let samples = vec![
            DeskRequest::Answer {
                mind: Slug("eureka".into()),
                subject: acct.clone(),
                authority: DeskAuthority::Operator,
                deciders: vec![acct.clone()],
                request: ForkAnswerRequest {
                    schema_version: RequestSchema::V0,
                    fork_id: "c:question:q1".into(),
                    options_hash: "sha256:00".into(),
                    answer: Some(ForkAnswer { choice: Some("A".into()), note: None }),
                    retracted: false,
                    retracts: None,
                    answered_at: "2026-11-10T12:00:00Z".into(),
                    request_id: "00000000-0000-4000-8000-000000000002".into(),
                },
            },
            DeskRequest::Answer {
                mind: Slug("eureka".into()),
                subject: acct.clone(),
                authority: DeskAuthority::Operator,
                deciders: vec![acct.clone()],
                request: ForkAnswerRequest {
                    schema_version: RequestSchema::V0,
                    fork_id: "c:question:q1".into(),
                    options_hash: "sha256:00".into(),
                    answer: None,
                    retracted: true,
                    retracts: Some("n1".into()),
                    answered_at: "2026-11-10T12:01:00Z".into(),
                    request_id: "00000000-0000-4000-8000-000000000003".into(),
                },
            },
            DeskRequest::Answer {
                mind: Slug("eureka".into()),
                subject: acct.clone(),
                authority: DeskAuthority::Member,
                deciders: vec![acct.clone()],
                request: ForkAnswerRequest {
                    schema_version: RequestSchema::V0,
                    fork_id: "c:question:q1".into(),
                    options_hash: "sha256:00".into(),
                    answer: Some(ForkAnswer { choice: None, note: Some("just a note".into()) }),
                    retracted: false,
                    retracts: None,
                    answered_at: "2026-11-10T12:02:00Z".into(),
                    request_id: "00000000-0000-4000-8000-000000000004".into(),
                },
            },
            DeskRequest::Forks {
                mind: Slug("eureka".into()),
                subject: acct.clone(),
                deciders: vec![acct],
                status: None,
                cursor: None,
                limit: ForkLimit::new(20).unwrap(),
            },
        ];
        for sample in samples {
            let wire_value = serde_json::to_value(&sample).unwrap();
            let errors: Vec<String> = validator.iter_errors(&wire_value).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "nullable DeskRequest must satisfy published schema: {errors:?}");
        }
    }
}
