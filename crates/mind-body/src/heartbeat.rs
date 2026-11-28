//! The heartbeat: the one process that decides which Persona wakes and when
//! (rulings `eureka-body:ruling:persona-only-heartbeat`,
//! `operator-mention-fills-initiative`).
//!
//! The beat is the configured `Config::beat_s`. When a beat falls (the beat has
//! passed since the last one) exactly one Persona wakes: `tempo::pick` over the
//! idle, released Minds, by how long each has waited since the heartbeat last
//! woke her, bent by a member addressing her and (a later cut) topics she
//! subscribed to. The operator or another Mind tagging or naming her wakes her
//! off the beat, once per message. There is no night wake until reflection and
//! consolidation return (map C4). Nothing is metered here: no meter and no model call.
//!
//! A wake starts her unit and nothing else: the heartbeat writes no mind (ruling
//! `persona-only-heartbeat`: her Mind is written only by Self sessions). It reads
//! her mind only for the names her projects go by. Busy is systemd's own: a
//! Persona whose unit is active is busy, and a start of an active unit is a no-op.
//!
//! The heartbeat owns `heartbeat.cc` and is its only writer. The brakes stay the
//! operator's and are read on every poll. The heartbeat never acks a delivery.
//!
//! A held swarm brake ends the poll before the mind or the mouth is touched.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use cultcache_rs::{CultCache, DatabaseEntry, SingleFileMessagePackBackingStore};
use eureka_pipeline::{OrgRepo, PipelineKind, RunTurn, Slug};
use huginn_mind::PipelineFacts;

use crate::address::{Addressee, Name, is_for, project_names};
use crate::chat_client::{Basis, Chat, ChatDelivery, ChatPending, Form};
use crate::control::{ControlSource, Effective, FileSource, HeldReason, SwarmEffective, read_effective, read_envelope, set_mode_world_readable};
use crate::launch::{Clock, Launcher};
use crate::persona::TraceView;
use crate::projection::{decided, failed_run, owes};
use crate::queue::{MindPort, headers, in_force, of_kind};
use crate::tempo::{self, Standing};

/// How many handled operator mentions the state remembers.
const MENTIONS_KEPT: usize = 64;
/// The most pages of pending chat one poll reads for one Persona.
const PENDING_PAGES: usize = 16;
/// How long after one failed wake the next may come, in seconds; each failure in a row doubles it, up to the beat.
const BACKOFF_BASE_S: i64 = 20;
/// The beat, in seconds, when `HEARTBEAT_BEAT_S` is not set.
pub const DEFAULT_BEAT_S: u32 = 1800;

/// Who a Persona is, for the two things the heartbeat matches on: the Matrix
/// user id its tags carry, and the names a message may call it by. Each Mind is
/// its own Huginn daemon, so the entry also carries the daemon the Persona's
/// control, runs and launches are read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonaId {
    pub slug: Slug,
    pub public_name: String,
    pub handle: String,
    pub matrix_id: String,
    pub huginn: SocketAddr,
}

impl PersonaId {
    /// `slug,handle,Public Name,@user:server,rudp://<ip>:<port>`.
    pub fn parse(spec: &str) -> Result<Self> {
        const SHAPE: &str =
            "a persona is slug,handle,public name,matrix id,rudp://<ip>:<port> of her Huginn";
        let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
        let [slug, handle, public_name, matrix_id, huginn] = parts.as_slice() else {
            bail!(SHAPE)
        };
        if parts.iter().any(|part| part.is_empty()) {
            bail!(SHAPE);
        }
        let huginn = huginn
            .strip_prefix("rudp://")
            .and_then(|address| address.parse::<SocketAddr>().ok())
            .ok_or_else(|| anyhow!(SHAPE))?;
        let slug = Slug((*slug).to_string());
        slug.validate_slug()
            .map_err(|_| anyhow!("a persona's slug is not a slug"))?;
        Ok(Self {
            slug,
            public_name: (*public_name).to_string(),
            handle: (*handle).to_string(),
            matrix_id: (*matrix_id).to_string(),
            huginn,
        })
    }
}

/// What the heartbeat is told that is not in the mind or the swarm store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub personas: Vec<PersonaId>,
    /// Sender ids that are the operator.
    pub operators: Vec<String>,
    /// Seconds between beats: `HEARTBEAT_BEAT_S`, else `DEFAULT_BEAT_S`.
    pub beat_s: u32,
}

impl Config {
    /// Refuses no Persona, a Persona twice, a beat of zero seconds, or an operator id that is also a Persona's: one
    /// sender is either the operator or a Mind, never both, or the wake rule could not tell which it heard.
    pub fn new(personas: Vec<PersonaId>, operators: Vec<String>, beat_s: u32) -> Result<Self> {
        if personas.is_empty() {
            bail!("no persona is configured");
        }
        if operators.iter().any(|operator| personas.iter().any(|persona| persona.matrix_id == *operator)) {
            bail!("an operator id is also a persona's matrix id");
        }
        if beat_s == 0 {
            bail!("the beat is zero seconds");
        }
        for (index, persona) in personas.iter().enumerate() {
            if personas
                .iter()
                .skip(index + 1)
                .any(|other| other.slug == persona.slug)
            {
                bail!("a persona is configured twice");
            }
        }
        Ok(Self {
            personas,
            operators,
            beat_s,
        })
    }
}

/// `heartbeat.cc`'s state: when the last beat fell, the operator messages
/// already answered with a wake (once per message, bounded), and when the
/// heartbeat last woke each Persona.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.heartbeat.state.v1", schema = "HeartbeatState")]
pub struct HeartbeatState {
    #[cultcache(key = 0)]
    pub last_beat_at: DateTime<Utc>,
    /// `<instance>:<event id>` of each operator message that woke a Persona.
    #[cultcache(key = 1)]
    pub handled_mentions: Vec<String>,
    /// When the heartbeat last started each Persona's turn, by instance slug.
    #[cultcache(key = 2, default)]
    pub last_turn_at: BTreeMap<String, DateTime<Utc>>,
    /// How many starts in a row the poll made for a send her trace holds owed, by instance slug, since it last saw her owe none: what the owed waker backs
    /// off by (`BACKOFF_BASE_S`, doubled by each, up to the beat). The poll's own record, so a trace that takes no writes still backs it off.
    #[cultcache(key = 3, default)]
    pub owed_starts: BTreeMap<String, u32>,
}

const STATE_KEY: &str = "state";

/// The swarm's addressing as the heartbeat last read it: each Mind's Matrix id and the names a delivery may call her (her own and her
/// projects'), in roster order. A cache of the stewardship records, written only by the heartbeat's poll; the Personas read it to rank
/// and show whom a delivery is for.
#[derive(Clone, Debug, Default, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.heartbeat.addressing.v1", schema = "HeartbeatAddressing")]
pub struct Addressing {
    #[cultcache(key = 0)]
    pub minds: Vec<Addressee>,
}

const ADDRESSING_KEY: &str = "addressing";

/// One instance's line in a poll's trace.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstanceTrace {
    pub instance: String,
    /// Retired: always none. Kept so the records `heartbeat.cc` holds from before the cut still decode (nothing migrates the file).
    pub vote_beat_s: Option<u32>,
    /// The urgency in force for her: 1000 when a member addresses her, else 0.
    pub urgency_permille: u16,
    /// A member's pending message addresses her.
    pub addressed: bool,
    pub busy: bool,
    pub released: bool,
    /// Seconds since her newest Persona turn; -1 when she has had none.
    pub idle_s: i64,
    /// `tempo::score` as text; empty when she was not eligible for the beat.
    pub score: String,
    pub note: String,
}

/// One poll that changed anything.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.heartbeat.poll_trace.v1", schema = "HeartbeatPollTrace")]
pub struct PollTrace {
    #[cultcache(key = 0)]
    pub at: DateTime<Utc>,
    /// The beat in force: `Config::beat_s`.
    #[cultcache(key = 1)]
    pub tempo_s: u32,
    #[cultcache(key = 2)]
    pub instances: Vec<InstanceTrace>,
    #[cultcache(key = 3)]
    pub launches: Vec<String>,
}

impl fmt::Display for PollTrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "poll at {} tempo {}s", self.at.to_rfc3339_opts(SecondsFormat::Secs, true), self.tempo_s)?;
        for row in &self.instances {
            write!(
                f,
                "  {}: urgency {} addressed {} busy {} released {} idle {}s score {:?}",
                row.instance, row.urgency_permille, row.addressed, row.busy, row.released, row.idle_s, row.score
            )?;
            if !row.note.is_empty() {
                write!(f, " note {}", row.note)?;
            }
            writeln!(f)?;
        }
        for launch in &self.launches {
            writeln!(f, "  launched {launch}")?;
        }
        Ok(())
    }
}

/// `heartbeat.cc`: the state and the trace, one writer.
pub trait Store {
    fn load(&self) -> Result<Option<HeartbeatState>>;
    fn save(&self, state: &HeartbeatState) -> Result<()>;
    fn record(&self, trace: &PollTrace) -> Result<()>;
    fn load_addressing(&self) -> Result<Option<Addressing>>;
    fn save_addressing(&self, addressing: &Addressing) -> Result<()>;
}

/// The lines a wake of one Mind is for: the line that woke her (none for the beat's) and the open-floor lines she took. The
/// one derivation: the poll records them as her handled keys, `woken_for` reads them back for her packet, and the simulator
/// hands her packet the same, so the simulator measures what live does.
pub(crate) fn claimed(waking: Option<&str>, floor: &[String]) -> Vec<String> {
    let mut events: Vec<String> = Vec::new();
    for event in waking.into_iter().chain(floor.iter().map(String::as_str)) {
        if !events.iter().any(|held| held == event) {
            events.push(event.to_owned());
        }
    }
    events
}

/// The lines the heartbeat woke `slug` for, as her handled keys name them (`slug:event`): what her packet reads as said to
/// her, so the wake and the packet cannot disagree about whose line it was.
pub fn woken_for(state: &HeartbeatState, slug: &str) -> Vec<String> {
    state.handled_mentions.iter().filter_map(|key| key.split_once(':').filter(|(who, _)| *who == slug).map(|(_, event)| event.to_owned())).collect()
}

/// What a Persona unit may read of `heartbeat.cc`: the swarm's addressing. Read-only.
pub trait HeartbeatView {
    fn addressing(&self) -> Result<Option<Addressing>>;
    /// When the store was last written, so a reader can tell a stale table; none when there is no store at all.
    fn written_at(&self) -> Option<DateTime<Utc>> {
        None
    }
    /// The lines the heartbeat woke `slug` for (`woken_for`): the poll records them before it starts her unit, so a start finds
    /// them. A view with no heartbeat behind it names none.
    fn woken_for(&self, _slug: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

/// The store as a CultCache single-file store under the unit's state directory.
/// It registers the state, the trace and the addressing and nothing else: a file still holding
/// any older document does not decode, and every use of it fails
/// naming the file. It is never migrated.
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn registered() -> Result<CultCache> {
        let mut cache = CultCache::new();
        cache.register_entry_type::<HeartbeatState>()?;
        cache.register_entry_type::<PollTrace>()?;
        cache.register_entry_type::<Addressing>()?;
        Ok(cache)
    }

    fn open(&self) -> Result<CultCache> {
        let mut cache = Self::registered()?;
        cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&self.path))?;
        cache.pull_all_backing_stores().with_context(|| self.refusal())?;
        // A pull now carries a record no registered type claims instead of refusing it; the writer still must not write beside one.
        if !cache.foreign_records().is_empty() {
            return Err(anyhow!(self.refusal()));
        }
        Ok(cache)
    }

    fn refusal(&self) -> String {
        format!("{} holds a document this heartbeat does not read (an old initiative store?): archive it, nothing migrates it", self.path.display())
    }

    /// The startup check: the file decodes, or does not exist.
    pub fn check(&self) -> Result<()> {
        self.load().map(|_| ())
    }

    fn settle(&self) -> Result<()> {
        set_mode_world_readable(&self.path)
    }
}

impl Store for FileStore {
    fn load(&self) -> Result<Option<HeartbeatState>> {
        self.snapshot()?.get::<HeartbeatState>(STATE_KEY)
    }

    fn save(&self, state: &HeartbeatState) -> Result<()> {
        self.open()?.put(STATE_KEY, state)?;
        self.settle()
    }

    fn record(&self, trace: &PollTrace) -> Result<()> {
        self.open()?.put(format!("{:020}", trace.at.timestamp_millis()), trace)?;
        self.settle()
    }

    fn load_addressing(&self) -> Result<Option<Addressing>> {
        self.snapshot()?.get::<Addressing>(ADDRESSING_KEY)
    }

    fn save_addressing(&self, addressing: &Addressing) -> Result<()> {
        self.open()?.put(ADDRESSING_KEY, addressing)?;
        self.settle()
    }
}

impl FileStore {
    /// The newest poll trace: what `mind-heartbeat timeline` prints.
    pub fn latest(&self) -> Result<Option<PollTrace>> {
        let mut all = self.snapshot()?.get_all_with_keys::<PollTrace>()?;
        all.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(all.pop().map(|(_, trace)| trace))
    }

    /// The file read without a lock and without a write, as the control stores are.
    fn snapshot(&self) -> Result<CultCache> {
        let mut cache = Self::registered()?;
        for envelope in FileSource::new(&self.path).snapshot().with_context(|| self.refusal())? {
            cache.put_raw_envelope(envelope).with_context(|| self.refusal())?;
        }
        Ok(cache)
    }
}

impl HeartbeatView for FileStore {
    fn addressing(&self) -> Result<Option<Addressing>> {
        self.load_addressing()
    }

    fn written_at(&self) -> Option<DateTime<Utc>> {
        std::fs::metadata(&self.path).and_then(|meta| meta.modified()).ok().map(DateTime::<Utc>::from)
    }

    fn woken_for(&self, slug: &str) -> Result<Vec<String>> {
        Ok(self.load()?.map(|state| woken_for(&state, slug)).unwrap_or_default())
    }
}

/// What the operator stores allow: the swarm brake, and each instance's own
/// reading (its brake and the swarm brake).
pub trait Control {
    fn envelope(&self) -> SwarmEffective;
    fn effective(&self, instance: &Slug) -> Effective;
}

/// The root-owned stores, through the one fail-closed readers.
pub struct FileControl;

impl Control for FileControl {
    fn envelope(&self) -> SwarmEffective {
        read_envelope()
    }

    fn effective(&self, instance: &Slug) -> Effective {
        read_effective(instance)
    }
}

/// One configured Persona organs: her mind and her mouth.
pub struct Seat<'a> {
    pub who: PersonaId,
    pub mind: &'a dyn MindPort,
    pub chat: &'a dyn Chat,
    /// Her trace, read-only: the one record of which lines she has decided.
    pub trace: &'a dyn TraceView,
}

pub struct Organs<'a> {
    pub seats: &'a [Seat<'a>],
    pub control: &'a dyn Control,
    pub launcher: &'a dyn Launcher,
    pub clock: &'a dyn Clock,
    pub store: &'a dyn Store,
}

/// What one poll did. Every outcome is an answer; only a store that cannot be
/// reached is an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The swarm brake is held; nothing else was touched.
    Held(HeldReason),
    Polled {
        launched: Vec<Slug>,
    },
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held(reason) => write!(f, "held: {reason:?}"),
            Self::Polled { launched } if launched.is_empty() => f.write_str("polled: no launch"),
            Self::Polled { launched } => write!(f, "polled: launched {}", launched.iter().map(|slug| slug.0.as_str()).collect::<Vec<_>>().join(", ")),
        }
    }
}

/// Every repo she stewards in force and the chat names of those repos: one query on her mind.
pub(crate) fn stewardships_of(mind: &dyn MindPort) -> Result<(Vec<Name>, Vec<OrgRepo>)> {
    let (mut names, mut repos) = (Vec::new(), Vec::new());
    for header in headers(mind, &in_force(of_kind(PipelineKind::Stewardship)))? {
        if let PipelineFacts::Stewardship { repo, names: listed, .. } = &header.facts {
            names.extend(project_names(repo, listed));
            repos.push(repo.clone());
        }
    }
    Ok((names, repos))
}

/// A member (anyone not the operator) has a pending delivery that addresses her: the beat's urgency. The one owner of
/// that reading: the poll's rows and the simulator's beat both ask it, over the deliveries the mouth would give her.
pub(crate) fn addressed_by_member(operators: &[String], who: &Addressee, pending: &[ChatDelivery]) -> bool {
    pending.iter().any(|delivery| !operators.contains(&delivery.sender) && is_for(who, delivery))
}

/// Who sent a line, as the wake rule sees them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Speaker {
    Operator,
    /// Another Mind of the roster.
    Mind,
    /// A human who is not the operator: a member.
    Member,
    /// The Persona herself.
    Her,
}

impl Speaker {
    fn human(self) -> bool {
        matches!(self, Self::Operator | Self::Member)
    }
}

/// The backstop of the wake rule: a Mind's explicit mention wakes her only while fewer than this many Mind lines in a row
/// came before it across her rooms (`LineFacts::mind_run`).
pub(crate) const MIND_RUN_BACKSTOP: usize = 4;

/// She is in a room's exchange when she has spoken there within this many minutes before the line: others talking on does
/// not keep her in it. A simulation plan may set another window; the live poll uses this one.
pub(crate) const EXCHANGE_MINUTES: i64 = 30;

/// Why a line wakes her, strongest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WakeCause {
    AddressedByHuman,
    Human,
    AddressedByMind,
}

/// What the room says about a line, beside the line: the facts `wakes` weighs, from `line_facts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LineFacts {
    /// How many lines her current Mind-only run held before this one: one run across every line the caller gives, so a
    /// loop cannot dodge the backstop by changing rooms. A human's line in a room the run has lines in ends it, and so
    /// does a silence of the exchange window: no line within it, and the next Mind's tag starts afresh.
    pub mind_run: usize,
    /// The line is in a room named for a repo she stewards (`own_rooms`). A direct message is hers by `address::is_for`.
    pub own_room: bool,
    /// She has spoken in the room's current exchange: the lines before this one that follow each other without a long gap.
    pub in_exchange: bool,
    /// No Mind of the roster has spoken in the line's room within the exchange window before it. `line_facts` sets it from
    /// the lines; the caller leaves it set only for the Mind the floor falls to (`floor_to`), and `wakes` reads it as hers.
    pub open_floor: bool,
}

/// Fail-safe: a caller that has not counted the Mind run is at the cap, so a Mind's line wakes no one; the room facts
/// are unknown, so none opens a wake.
impl Default for LineFacts {
    fn default() -> Self {
        Self { mind_run: usize::MAX, own_room: false, in_exchange: false, open_floor: false }
    }
}

/// One line of the rooms she sees, as `line_facts` weighs it: who said it, where, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FactLine<'a> {
    pub sender: &'a str,
    pub room: &'a str,
    pub at_ms: u64,
}

/// The facts of every line of an ordered list of the lines she sees, hers included: the one owner of the Mind run, her
/// rooms and her exchange, for the live poll and the simulator alike. `minds` is every Mind of the roster, her too.
/// Both count over the lines they are given and no others: the simulator gives every line of every room she is in; the poll
/// gives the pending deliveries and the mouth's context of each (at most 20 earlier lines of its room), because the mouth
/// shows her no room that has nothing pending. So live, a run that alternates rooms is counted per room that has
/// something pending, and an exchange 20 lines back is not seen; the simulator overstates the bound by that much.
pub(crate) fn line_facts(lines: &[FactLine], her: &str, minds: &[String], own_rooms: &[String], window_ms: u64) -> Vec<LineFacts> {
    let mut run = 0usize;
    let mut run_rooms: Vec<&str> = Vec::new();
    let mut last_at: Option<u64> = None;
    lines
        .iter()
        .enumerate()
        .map(|(at, line)| {
            // The run lapses with time: no line within the window before this one, and no run is left to count.
            if last_at.is_some_and(|last| line.at_ms.saturating_sub(last) > window_ms) {
                run = 0;
                run_rooms.clear();
            }
            last_at = Some(line.at_ms);
            let mind_run = run;
            if minds.iter().any(|mind| mind == line.sender) {
                run += 1;
                run_rooms.push(line.room);
            } else if run_rooms.contains(&line.room) {
                run = 0;
                run_rooms.clear();
            }
            let since = line.at_ms.saturating_sub(window_ms);
            LineFacts {
                mind_run,
                own_room: own_rooms.iter().any(|room| room == line.room),
                in_exchange: lines[..at].iter().any(|earlier| earlier.room == line.room && earlier.sender == her && earlier.at_ms >= since),
                open_floor: !lines[..at].iter().any(|earlier| earlier.room == line.room && earlier.at_ms >= since && minds.iter().any(|mind| *mind == earlier.sender)),
            }
        })
        .collect()
}

/// Her own rooms among `aliases`, read from her mind the way the poll reads her stewardships (`stewardships_of`): the drain's
/// input. An unreadable mind is an error for the caller to report, never an empty answer.
pub fn own_rooms_among<'a>(mind: &dyn MindPort, aliases: impl IntoIterator<Item = &'a str>) -> Result<Vec<String>> {
    let (_, repos) = stewardships_of(mind)?;
    Ok(own_rooms(repos.iter().map(|repo| repo.0.as_str()), aliases))
}

/// Which of `aliases` are her own rooms: those named for a repo she stewards (`#huginn:gamecult.org` for `GameCult/Huginn`),
/// case-blind. A direct message is hers by `address::is_for`, not by name.
pub(crate) fn own_rooms<'r, 'a>(repos: impl IntoIterator<Item = &'r str>, aliases: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let names: Vec<&str> = repos.into_iter().map(|repo| repo.rsplit_once('/').map_or(repo, |(_, name)| name)).collect();
    let mut found: Vec<String> = Vec::new();
    for alias in aliases {
        let local = alias.strip_prefix('#').map(|rest| rest.split_once(':').map_or(rest, |(local, _)| local));
        if local.is_some_and(|local| names.iter().any(|name| name.eq_ignore_ascii_case(local))) && !found.iter().any(|held| held == alias) {
            found.push(alias.to_owned());
        }
    }
    found
}

/// Whether a line in her rooms wakes `who` off the beat, and why: the one owner of the wake rule, asked by the heartbeat's
/// poll and by the simulator. A human's line wakes her in her own room (a direct message, or a room named for a repo she
/// stewards), and in a public room only when it addresses her or continues an exchange she is in. A Mind's line wakes
/// her only by an explicit mention (a Matrix mention of her or a reply to her, never a name in prose), in any room, and
/// only while fewer than `MIND_RUN_BACKSTOP` Mind lines in a row came before it across her rooms.
pub(crate) fn wakes(who: &Addressee, delivery: &ChatDelivery, speaker: Speaker, facts: LineFacts) -> Option<WakeCause> {
    // Only a new message wakes her: an edit of a line, or a notice, never does, whoever sent it.
    if speaker == Speaker::Her || delivery.form != Form::Message {
        return None;
    }
    let addressed = is_for(who, delivery);
    if speaker.human() {
        let wakes = addressed || facts.own_room || facts.in_exchange || facts.open_floor;
        return wakes.then_some(if addressed { WakeCause::AddressedByHuman } else { WakeCause::Human });
    }
    let explicit = delivery.mentions.iter().any(|id| id == who.matrix_id()) || matches!(delivery.basis, Some(Basis::Tag | Basis::Reply));
    (explicit && facts.mind_run < MIND_RUN_BACKSTOP).then_some(WakeCause::AddressedByMind)
}

/// One Mind that has a line pending, as the open floor sees her: the line as her mouth gave it, whether its room's floor is open
/// to her (`LineFacts::open_floor`), and her standing in the beat's pick.
pub(crate) struct Hearer<'a> {
    pub addressee: &'a Addressee,
    pub delivery: ChatDelivery,
    pub open: bool,
    pub standing: Standing,
}

/// The one Mind an open line falls to, as an index into `hearers`: a member's untagged new message in a public room that
/// names no Mind of the roster, when no Mind has spoken there within the exchange window. She is the beat's pick
/// (`tempo::pick`) among the hearers whose floor is open, so the poll and the simulator choose the same one. None when the
/// line is not open or no hearer is eligible.
pub(crate) fn floor_to(hearers: &[Hearer], speaker: Speaker, beat_s: u32) -> Option<usize> {
    if !open_line(hearers, speaker) {
        return None;
    }
    let candidates: Vec<usize> = (0..hearers.len()).filter(|at| hearers[*at].open).collect();
    let standings: Vec<Standing> = candidates.iter().map(|at| hearers[*at].standing.clone()).collect();
    tempo::pick(&standings, beat_s).map(|at| candidates[at])
}

/// Whether a line is the floor's at all: a member's untagged message, not direct, naming no Mind of the roster to any hearer of
/// it. Whether anyone is eligible to take it is `floor_to`'s.
pub(crate) fn open_line(hearers: &[Hearer], speaker: Speaker) -> bool {
    !hearers.is_empty() && speaker == Speaker::Member && !hearers.iter().any(|hearer| hearer.delivery.is_direct || !hearer.delivery.mentions.is_empty() || is_for(hearer.addressee, &hearer.delivery))
}

/// Every Mind's standing in the pick, from the heartbeat's state: eligible when idle and released.
fn standings_of(rows: &[Row], state: &HeartbeatState, now: DateTime<Utc>, config: &Config) -> Vec<Standing> {
    rows.iter()
        .map(|row| {
            let last = state.last_turn_at.get(&row.slug().0).copied();
            Standing {
                slug: row.slug().0.clone(),
                eligible: row.idle() && !row.cooling(now, config.beat_s),
                waited_s: last.map(|turn| u64::try_from((now - turn).num_seconds()).unwrap_or(0)),
                last_turn_ms: last.map(|turn| turn.timestamp_millis()),
                // The seam for topic subscriptions (a later cut): a Mind's nearest subscription scores her deliveries here.
                topic_permille: 0,
                addressed_by_member: row.addressed_by_member(config),
            }
        })
        .collect()
}

impl Config {
    /// Who sent a delivery, as `wakes` sees them.
    fn speaker(&self, who: &Addressee, delivery: &ChatDelivery) -> Speaker {
        if delivery.sender == who.matrix_id() {
            Speaker::Her
        } else if self.operators.contains(&delivery.sender) {
            Speaker::Operator
        } else if self.personas.iter().any(|mind| mind.matrix_id == delivery.sender) {
            Speaker::Mind
        } else {
            Speaker::Member
        }
    }
}

/// The facts of each of `pending` (in seq order), over the lines she can see: every delivery's context lines before it,
/// then the delivery, merged in time order and each line once. The mouth's context is the room's own earlier lines, hers
/// among them, so the Mind run and her exchange read as the simulator's room gives them.
pub(crate) fn pending_facts(pending: &[&ChatDelivery], her: &str, minds: &[String], own_rooms: &[String]) -> Vec<LineFacts> {
    let mut lines: Vec<(FactLine, Option<usize>)> = Vec::new();
    for (index, delivery) in pending.iter().enumerate() {
        let room = delivery.room_alias.as_str();
        for context in &delivery.context {
            if !lines.iter().any(|(held, _)| held.room == room && held.sender == context.sender && held.at_ms == context.at_unix_ms) {
                lines.push((FactLine { sender: &context.sender, room, at_ms: context.at_unix_ms }, None));
            }
        }
        match lines.iter_mut().find(|(held, _)| held.room == room && held.sender == delivery.sender && held.at_ms == delivery.at_unix_ms) {
            Some((_, slot)) => *slot = Some(index),
            None => lines.push((FactLine { sender: &delivery.sender, room, at_ms: delivery.at_unix_ms }, Some(index))),
        }
    }
    lines.sort_by_key(|(line, _)| line.at_ms);
    let facts = line_facts(&lines.iter().map(|(line, _)| *line).collect::<Vec<_>>(), her, minds, own_rooms, u64::try_from(EXCHANGE_MINUTES * 60_000).unwrap_or_default());
    let mut of = vec![LineFacts::default(); pending.len()];
    for ((_, slot), facts) in lines.iter().zip(facts) {
        if let Some(index) = slot {
            of[*index] = facts;
        }
    }
    of
}

/// The mouth pages a pending answer, so fewer deliveries may come than wait.
/// The heartbeat acks nothing: it asks again after the highest seq it has until
/// the answer is empty. A mouth that never empties is cut off at `PENDING_PAGES`.
/// The answer's first page is the one that carries the room tail, and every later page adds its deliveries to it.
pub(crate) fn read_pending(chat: &dyn Chat) -> Result<ChatPending> {
    let mut all = chat.pending(0)?;
    let mut after = all.deliveries.iter().map(|delivery| delivery.seq).max().unwrap_or(0);
    for _ in 1..PENDING_PAGES {
        if after == 0 {
            break;
        }
        let mut page = chat.pending(after)?;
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

/// The facts of each of a row's pending lines (in seq order, as `pending`), the open floor narrowed to the events in `taken`.
fn row_facts(row: &Row, pending: &[&ChatDelivery], minds: &[String], taken: &[String]) -> Vec<LineFacts> {
    let mut facts = pending_facts(pending, row.addressee.matrix_id(), minds, &row.own_rooms);
    for (delivery, facts) in pending.iter().zip(&mut facts) {
        facts.open_floor &= taken.contains(&delivery.event_id);
    }
    facts
}

/// Whether a Mind's claim on a line stands: her turn on it is running, or her trace holds it decided. The claim of a Mind whose
/// unit is idle and whose trace does not hold the line (her turn failed, died or never started) has lapsed; one whose trace could
/// not be read is kept.
fn claim_stands(rows: &[Row], who: &str, event: &str) -> bool {
    rows.iter().find(|row| row.slug().0 == who).is_none_or(|row| !row.idle() || row.done.as_ref().is_none_or(|done| done.contains(event)))
}

/// What the open floor decides over the pending lines: per row, the events that fall to her, and whether she holds a hello
/// another Mind has taken.
struct Floor {
    won: Vec<Vec<String>>,
    /// She holds an open hello that another Mind took and that is still within the exchange window: it is spoken for, and the
    /// beat does not hand it to her too.
    spoken_for: Vec<bool>,
}

/// Whether a line is still the floor's to give: said within the exchange window before `now`. A taken line's handled key is
/// forgotten at `MENTIONS_KEPT`; an old line is no one's to take whatever the keys remember.
fn fresh(delivery: &ChatDelivery, now: DateTime<Utc>) -> bool {
    let window_ms = u64::try_from(EXCHANGE_MINUTES * 60_000).unwrap_or_default();
    u64::try_from(now.timestamp_millis()).unwrap_or_default().saturating_sub(delivery.at_unix_ms) <= window_ms
}

/// Each pending open line is judged once, over every row that holds it. A line some Mind already took (a handled key for its
/// event) is not judged again, and is spoken for to every other Mind that holds it. A Mind in `passed_over` (her start failed
/// this poll) is not eligible: the line falls to the next of the pick, as the beat's does.
fn floors(rows: &[Row], state: &HeartbeatState, now: DateTime<Utc>, config: &Config, minds: &[String], passed_over: &[String]) -> Floor {
    let mut standings = standings_of(rows, state, now, config);
    for standing in &mut standings {
        standing.eligible &= !passed_over.contains(&standing.slug);
    }
    let sorted: Vec<Vec<&ChatDelivery>> = rows
        .iter()
        .map(|row| {
            let mut pending: Vec<&ChatDelivery> = row.pending.iter().collect();
            pending.sort_by_key(|delivery| delivery.seq);
            pending
        })
        .collect();
    let raw: Vec<Vec<LineFacts>> = rows.iter().zip(&sorted).map(|(row, pending)| pending_facts(pending, row.addressee.matrix_id(), minds, &row.own_rooms)).collect();
    let mut floor = Floor { won: vec![Vec::new(); rows.len()], spoken_for: vec![false; rows.len()] };
    for (index, row) in rows.iter().enumerate() {
        for delivery in &sorted[index] {
            let event = delivery.event_id.as_str();
            let held: Vec<(usize, usize)> = (0..rows.len()).filter_map(|at| Some((at, sorted[at].iter().position(|held| held.event_id == event)?))).collect();
            // Judged once, by the first row that holds it.
            if held.first().map(|(at, _)| *at) != Some(index) || !fresh(delivery, now) {
                continue;
            }
            let hearers: Vec<Hearer> = held.iter().map(|(at, place)| Hearer { addressee: &rows[*at].addressee, delivery: sorted[*at][*place].clone(), open: raw[*at][*place].open_floor, standing: standings[*at].clone() }).collect();
            let speaker = config.speaker(&row.addressee, delivery);
            if !open_line(&hearers, speaker) {
                continue;
            }
            let takers: Vec<&str> = state.handled_mentions.iter().filter_map(|key| key.split_once(':').filter(|(who, held)| *held == event && claim_stands(rows, who, held)).map(|(who, _)| who)).collect();
            if !takers.is_empty() {
                for (at, place) in &held {
                    floor.spoken_for[*at] |= raw[*at][*place].open_floor && takers.iter().any(|who| *who != rows[*at].slug().0);
                }
            } else if let Some(winner) = floor_to(&hearers, speaker, config.beat_s)
                && let Some(at) = rows.iter().position(|other| other.slug().0 == hearers[winner].standing.slug)
            {
                floor.won[at].push(event.to_owned());
            }
        }
    }
    floor
}

/// How long after the last of `run` failed or unpaid starts in a row the next may come, in seconds: `BACKOFF_BASE_S`, doubled by each, up to the beat.
fn backoff(run: u32, beat_s: u32) -> i64 {
    BACKOFF_BASE_S.saturating_mul(1i64 << run.saturating_sub(1).min(30)).min(i64::from(beat_s))
}

struct Row<'a> {
    seat: &'a Seat<'a>,
    released: bool,
    /// Her unit is active.
    busy: bool,
    pending: Vec<ChatDelivery>,
    /// Whom a delivery may address in her: her roster names and her projects' names as the last poll that read her pending chat left them.
    addressee: Addressee,
    /// Her rooms among the pending deliveries': those named for a repo she stewards, as the last poll read her stewardships.
    own_rooms: Vec<String>,
    /// The lines her trace holds decided (`projection::decided`), as the drain reads them; none when it could not be read, and then no line is judged.
    done: Option<BTreeSet<String>>,
    /// How many of her last records are failures in a row, and when the last was made.
    failures: (u32, Option<DateTime<Utc>>),
    /// Her trace holds a send still owed: the poll starts her for it, and no one else.
    owes: bool,
    /// How many starts in a row the poll made for a send owed, and when it last started her (`HeartbeatState::owed_starts`, `last_turn_at`).
    owed_starts: (u32, Option<DateTime<Utc>>),
    note: String,
}

impl Row<'_> {
    fn slug(&self) -> &Slug {
        &self.seat.who.slug
    }

    fn idle(&self) -> bool {
        self.released && !self.busy
    }

    /// A failed wake is waited out before the next: `BACKOFF_BASE_S`, doubled by each failure in a row her trace holds, to the beat.
    fn cooling(&self, now: DateTime<Utc>, beat_s: u32) -> bool {
        let (run, at) = self.failures;
        run > 0 && at.is_some_and(|at| (now - at).num_seconds() < backoff(run, beat_s))
    }

    /// A start for a send owed that left it owed is waited out the same way, by the poll's own count of them: the trace need not take a write for it.
    fn owed_cooling(&self, now: DateTime<Utc>, beat_s: u32) -> bool {
        let (run, at) = self.owed_starts;
        run > 0 && at.is_some_and(|at| (now - at).num_seconds() < backoff(run, beat_s))
    }

    /// A member (not the operator) has a pending message that names or tags her.
    fn addressed_by_member(&self, config: &Config) -> bool {
        addressed_by_member(&config.operators, &self.addressee, &self.pending)
    }
}

enum Woke {
    Started,
    Busy,
    Refused(String),
}

/// The one way the heartbeat wakes a Persona: her brake read again, then her
/// unit started unless it is active. No run is opened and nothing is admitted.
fn wake(organs: &Organs, row: &Row) -> Woke {
    let turn = RunTurn::PersonaTurn;
    if !matches!(organs.control.effective(row.slug()), Effective::Released(_)) {
        return Woke::Refused("the brake is held".into());
    }
    if organs.launcher.alive(row.slug(), turn) {
        return Woke::Busy;
    }
    match organs.launcher.start(row.slug(), turn) {
        Ok(()) => Woke::Started,
        Err(error) => Woke::Refused(format!("start failed: {error}")),
    }
}

/// One poll.
pub fn poll(organs: &Organs, config: &Config) -> Result<Outcome> {
    if let SwarmEffective::Held(reason) = organs.control.envelope() {
        return Ok(Outcome::Held(reason));
    }
    let now = organs.clock.now();
    let stored = organs.store.load()?;
    let mut state = stored.clone().unwrap_or(HeartbeatState { last_beat_at: DateTime::<Utc>::UNIX_EPOCH, handled_mentions: vec![], last_turn_at: BTreeMap::new(), owed_starts: BTreeMap::new() });
    let mut eventful = false;
    // The table as the last poll left it; unreadable counts as none, is noted in the trace, and is not overwritten.
    let (stored_addressing, addressing_unread) = match organs.store.load_addressing() {
        Ok(found) => (found.unwrap_or_default(), None),
        Err(error) => (Addressing::default(), Some(format!("addressing unread: {error}"))),
    };

    let mut rows: Vec<Row> = Vec::new();
    for seat in organs.seats {
        let released = matches!(organs.control.effective(&seat.who.slug), Effective::Released(_));
        let busy = organs.launcher.alive(&seat.who.slug, RunTurn::PersonaTurn);
        // Her last-read names when the table holds her, else her roster names alone.
        let roster = Addressee::new(&seat.who.matrix_id, [seat.who.public_name.as_str(), seat.who.handle.as_str()]);
        let kept = stored_addressing.minds.iter().find(|stored| stored.matrix_id() == seat.who.matrix_id).cloned().unwrap_or_else(|| roster.clone());
        let mut row = Row { seat, released, busy, pending: vec![], addressee: kept, own_rooms: vec![], done: None, failures: (0, None), owes: false, owed_starts: (state.owed_starts.get(&seat.who.slug.0).copied().unwrap_or(0), state.last_turn_at.get(&seat.who.slug.0).copied()), note: String::new() };
        // Pending chat, read-only, for a released Mind.
        if row.released {
            match seat.trace.records() {
                Ok(records) => {
                    row.done = Some(decided(&records).into_iter().map(str::to_owned).collect());
                    row.failures = failed_run(&records);
                    row.owes = owes(&records);
                }
                Err(error) => {
                    eventful = true;
                    row.note = format!("trace unread: {error:#}");
                }
            }
            match read_pending(seat.chat) {
                Ok(pending) => row.pending = pending.deliveries,
                Err(_) => {
                    eventful = true;
                    row.note = "chat: pending failed".into();
                }
            }
            // Her projects' names address her too; read only when something is pending. A failed read keeps her last-read row.
            if !row.pending.is_empty() {
                match stewardships_of(seat.mind) {
                    Ok((names, repos)) => {
                        row.own_rooms = own_rooms(repos.iter().map(|repo| repo.0.as_str()), row.pending.iter().map(|delivery| delivery.room_alias.as_str()));
                        row.addressee = roster.with_stewardships(names, repos);
                    }
                    Err(error) => row.note = format!("{} stewardship names unread: {error}", row.note).trim().to_string(),
                }
            }
        }
        rows.push(row);
    }

    // A claim whose turn did not decide its line has lapsed, and is dropped. Her trace is the one record of what she decided: a Mind
    // whose unit is not running and whose trace does not hold the line decided did not take it, and the open floor judges it afresh.
    state.handled_mentions.retain(|key| key.split_once(':').is_none_or(|(who, event)| claim_stands(&rows, who, event)));

    // A trace read that holds no send owed ends the count of starts made for one.
    for row in rows.iter().filter(|row| row.done.is_some() && !row.owes) {
        state.owed_starts.remove(&row.slug().0);
    }

    let beat_s = config.beat_s;
    let mut launches: Vec<String> = Vec::new();
    let mut launched: Vec<Slug> = Vec::new();

    // Off the beat: a line that wakes her by `wakes`, once per message. It does not wait for the beat; it needs her idle and
    // released. The open floor is decided first, over every Mind's pending lines, so one Mind of the roster takes each.
    let minds: Vec<String> = config.personas.iter().map(|mind| mind.matrix_id.clone()).collect();
    // A Mind whose start failed on a line the floor gave her passes it on: the next of the pick takes it in the same poll. One whose
    // last wakes failed is waited out (`cooling`) and passes the floor on likewise.
    let mut passed_over: Vec<String> = Vec::new();
    let mut tried: Vec<usize> = Vec::new();
    'floor: loop {
        let floor = floors(&rows, &state, now, config, &minds, &passed_over).won;
        for (index, row) in rows.iter_mut().enumerate() {
            if !row.idle() || tried.contains(&index) || row.cooling(now, beat_s) {
                continue;
            }
            let slug = row.slug().clone();
            // The first line that wakes her and her trace does not hold decided: that, and only that, decides whether she is woken.
            let mentioned = {
                let mut pending: Vec<&ChatDelivery> = row.pending.iter().collect();
                pending.sort_by_key(|delivery| delivery.seq);
                let facts = row_facts(row, &pending, &minds, &floor[index]);
                pending
                    .into_iter()
                    .zip(facts)
                    .filter(|(delivery, facts)| wakes(&row.addressee, delivery, config.speaker(&row.addressee, delivery), *facts).is_some())
                    .map(|(delivery, _)| delivery.event_id.clone())
                    .find(|event| row.done.as_ref().is_some_and(|done| !done.contains(event)))
            };
            // A send her trace holds owed starts her, whatever the room says: it is hers alone, and waits out her failed wakes like any wake, and the
            // starts the poll has made for it that left it owed.
            if mentioned.is_none() && row.owes {
                if row.owed_cooling(now, beat_s) {
                    continue;
                }
                tried.push(index);
                match wake(organs, row) {
                    Woke::Started => {
                        state.last_turn_at.insert(slug.0.clone(), now);
                        *state.owed_starts.entry(slug.0.clone()).or_insert(0) += 1;
                        row.busy = true;
                        launches.push(slug.0.clone());
                        launched.push(slug);
                    }
                    Woke::Refused(why) => row.note = why,
                    Woke::Busy => row.busy = true,
                }
                continue;
            }
            let Some(event) = mentioned else { continue };
            tried.push(index);
            // The wake's lines are recorded before her unit starts, so the start reads them. A start that does not happen leaves the
            // claim to lapse (`claim_stands`): she is neither running nor has she decided the line.
            for event in claimed(Some(&event), &floor[index]) {
                let key = format!("{}:{event}", slug.0);
                if !state.handled_mentions.contains(&key) {
                    state.handled_mentions.push(key);
                }
            }
            let excess = state.handled_mentions.len().saturating_sub(MENTIONS_KEPT);
            state.handled_mentions.drain(..excess);
            organs.store.save(&state)?;
            match wake(organs, row) {
                Woke::Started => {
                    state.last_turn_at.insert(slug.0.clone(), now);
                    row.busy = true;
                    launches.push(slug.0.clone());
                    launched.push(slug);
                }
                refused => {
                    match refused {
                        Woke::Refused(why) => row.note = why,
                        _ => row.busy = true,
                    }
                    if !floor[index].is_empty() {
                        passed_over.push(slug.0);
                        continue 'floor;
                    }
                }
            }
        }
        break;
    }

    // On the beat: when the beat has passed, one wake for the winner of the pick.
    let due = (now - state.last_beat_at).num_seconds() >= i64::from(beat_s);
    let standings = standings_of(&rows, &state, now, config);
    // A winner whose unit cannot start loses the beat to the next of the pick, so
    // one failing Mind never starves the others; a wake ends the beat.
    let mut passed: Vec<Standing> = standings.clone();
    // A hello another Mind took is spoken for: the beat does not give it to a second Mind.
    for (at, spoken) in floors(&rows, &state, now, config, &minds, &[]).spoken_for.into_iter().enumerate() {
        passed[at].eligible &= !spoken;
    }
    while due && let Some(winner) = tempo::pick(&passed, beat_s) {
        match wake(organs, &rows[winner]) {
            Woke::Started => {
                let slug = rows[winner].slug().clone();
                state.last_beat_at = now;
                state.last_turn_at.insert(slug.0.clone(), now);
                rows[winner].busy = true;
                launches.push(slug.0.clone());
                launched.push(slug);
                break;
            }
            Woke::Busy => rows[winner].busy = true,
            Woke::Refused(why) => rows[winner].note = why,
        }
        passed[winner].eligible = false;
    }

    if stored.as_ref() != Some(&state) {
        organs.store.save(&state)?;
    }
    let addressing = Addressing { minds: rows.iter().map(|row| row.addressee.clone()).collect() };
    match addressing_unread {
        None if addressing != stored_addressing => organs.store.save_addressing(&addressing)?,
        None => {}
        Some(note) => {
            eventful = true;
            if let Some(first) = rows.first_mut() {
                first.note = format!("{} {note}", first.note).trim().to_string();
            }
        }
    }
    if eventful || !launches.is_empty() || rows.iter().any(|row| !row.note.is_empty()) {
        let trace = PollTrace {
            at: now,
            tempo_s: beat_s,
            instances: rows
                .iter()
                .zip(&standings)
                .map(|(row, standing)| InstanceTrace {
                    instance: row.slug().0.clone(),
                    vote_beat_s: None,
                    urgency_permille: tempo::urgency_permille(standing),
                    addressed: standing.addressed_by_member,
                    busy: row.busy,
                    released: row.released,
                    idle_s: standing.waited_s.map_or(-1, |waited| i64::try_from(waited).unwrap_or(i64::MAX)),
                    score: if standing.eligible { format!("{:.3}", tempo::score(standing, beat_s)) } else { String::new() },
                    note: row.note.clone(),
                })
                .collect(),
            launches,
        };
        organs.store.record(&trace).context("the heartbeat trace could not be written")?;
    }
    Ok(Outcome::Polled { launched })
}

#[cfg(test)]
mod tests;
