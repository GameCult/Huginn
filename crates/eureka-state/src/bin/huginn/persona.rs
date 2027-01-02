//! `huginn persona`: get, put, privacy-stripped public-Matrix `seed`, and
//! surgical delta verbs (`memory`, `bond`, `mood`, `intention`) over CAS.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use chrono::{DateTime, Duration, Utc};
use clap::{Args, Subcommand, ValueEnum};
use huginn_mind::eureka_pipeline::{Short, Slug};
use huginn_mind::persona::validate_document;
use huginn_mind::{
    Faculty, HuginnMindResponse, MindRefusal, PersonaPutOutcome, PipelineProvenance,
};
use eureka_state::ClientError;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::{Settings, TOOL};
use crate::door;
use crate::trouble::Trouble;
use crate::{PersonaCommand, refused, say, unexpected};

const CAS_ATTEMPTS: usize = 3;

const TARGET_KINDS: [&str; 13] = [
    "person",
    "repo",
    "scene",
    "system",
    "room",
    "artifact",
    "concept",
    "relationship",
    "self",
    "community",
    "thread",
    "document",
    "runtime",
];

const RELATIONSHIP_KINDS: [&str; 11] = [
    "ally",
    "friend",
    "collaborator",
    "mentor",
    "ward",
    "rival",
    "audience",
    "community_member",
    "self_relation",
    "unknown",
    "custom",
];

const THOUGHT_STATUSES: [&str; 6] = [
    "draft",
    "active",
    "cooling",
    "crystallized",
    "resolved",
    "retired",
];

#[derive(Subcommand, Debug)]
pub enum MemoryCommand {
    /// Add an anchored thought to thoughtMemory.{shortTerm,memories,incubation}.
    Add(Box<MemoryAddCli>),
    /// Retire, resolve, or crystallize an existing thoughtMemory entry by id.
    Retire {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// Target status (crystallized moves shortTerm/incubation entries into memories).
        #[arg(long, value_enum, default_value_t = RetireStatus::Retired)]
        status: RetireStatus,
        /// The entry id to update.
        id: String,
    },
    /// Hard-delete one or more thoughtMemory entries by id across shortTerm, memories, and incubation.
    Drop {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// Entry id(s) to remove.
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Remove retired/resolved entries from thoughtMemory.{shortTerm,memories,incubation} and optionally cap shortTerm (shielding private/room:! entries).
    Prune {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// Keep at most N newest entries in thoughtMemory.shortTerm after removing retired/resolved entries.
        #[arg(long)]
        keep_short_term: Option<usize>,
    },
}

#[derive(Args, Debug)]
pub struct MemoryAddCli {
    #[arg(long, value_parser = crate::faculty)]
    pub faculty: Faculty,
    /// The writing agent's name.
    #[arg(long)]
    pub agent: String,
    /// The writing session; else HUGINN_SESSION.
    #[arg(long)]
    pub session: Option<String>,
    /// The thought's summary text.
    #[arg(long)]
    pub summary: String,
    /// Which thoughtMemory pool to write into.
    #[arg(long, value_enum, default_value_t = MemoryKind::ShortTerm)]
    pub kind: MemoryKind,
    /// Explicit id (default: generated m-... or w-...).
    #[arg(long)]
    pub id: Option<String>,
    /// Target kind (default: self).
    #[arg(long)]
    pub target_kind: Option<String>,
    /// Target id (default: current instance when target is self).
    #[arg(long)]
    pub target_id: Option<String>,
    /// Optional target label.
    #[arg(long)]
    pub target_label: Option<String>,
    /// Optional tension text.
    #[arg(long)]
    pub tension: Option<String>,
    /// Optional actionImplication text.
    #[arg(long)]
    pub action_implication: Option<String>,
    /// Optional claim text.
    #[arg(long)]
    pub claim: Option<String>,
    /// Optional question text.
    #[arg(long)]
    pub question: Option<String>,
    /// Importance / intensity in [0, 1].
    #[arg(long, allow_hyphen_values = true)]
    pub importance: Option<f64>,
    /// Valence in [-1, 1].
    #[arg(long, allow_hyphen_values = true)]
    pub valence: Option<f64>,
    /// Public tags (private and room:! tags are rejected).
    #[arg(long = "tag")]
    pub tags: Vec<String>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    #[value(name = "short-term")]
    ShortTerm,
    Memory,
    Incubation,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetireStatus {
    Retired,
    Resolved,
    Crystallized,
}

#[derive(Subcommand, Debug)]
pub enum BondCommand {
    /// Create or update a person bond in affect.socialBonds[].
    Update {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// The person id (object.kind == "person" && object.id == <ID>).
        #[arg(long)]
        person: String,
        /// Optional person display label.
        #[arg(long)]
        label: Option<String>,
        /// Relationship kind (ally, friend, collaborator, mentor, ward, rival, audience, community_member, self_relation, unknown, custom).
        #[arg(long)]
        kind: Option<String>,
        /// Custom relationship kind (required when --kind custom).
        #[arg(long)]
        custom_kind: Option<String>,
        /// Bond summary (required when creating a new bond).
        #[arg(long)]
        summary: Option<String>,
        /// Reason for updating an existing summary (rotates prior summary/updatedAt into lastEvidence).
        #[arg(long)]
        why: Option<String>,
        /// Trust in [0, 1] or signed delta (+N / -N, clamped to [0, 1]).
        #[arg(long, allow_hyphen_values = true)]
        trust: Option<String>,
        /// Tension in [0, 1] or signed delta (+N / -N, clamped to [0, 1]).
        #[arg(long, allow_hyphen_values = true)]
        tension: Option<String>,
        /// Intensity in [0, 1] or signed delta (+N / -N, clamped to [0, 1]).
        #[arg(long, allow_hyphen_values = true)]
        intensity: Option<String>,
        /// Thought status (draft, active, cooling, crystallized, resolved, retired).
        #[arg(long)]
        status: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum MoodCommand {
    /// Set or clear a named feeling in affect.moodDimensions[] and/or update activationProfile.situationalState.<axis>.
    Set {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// Named feeling to set (trimmed and lowercased).
        #[arg(long)]
        feeling: Option<String>,
        /// Feeling intensity in [0, 1] (required with --feeling).
        #[arg(long, allow_hyphen_values = true)]
        value: Option<f64>,
        /// Optional source for --feeling.
        #[arg(long)]
        source: Option<String>,
        /// Named feeling to remove from affect.moodDimensions[].
        #[arg(long)]
        clear_feeling: Option<String>,
        /// Situational mood axis name (e.g. valence, arousal, dominance).
        #[arg(long)]
        axis: Option<String>,
        /// Axis activation in [0, 1] or signed delta (+N / -N, clamped to [0, 1]) (required with --axis).
        #[arg(long, allow_hyphen_values = true)]
        activation: Option<String>,
        /// Optional axis baseline mean in [0, 1] (requires --axis).
        #[arg(long, allow_hyphen_values = true)]
        mean: Option<f64>,
        /// Optional axis plasticity in [0, 1] (requires --axis).
        #[arg(long, allow_hyphen_values = true)]
        plasticity: Option<f64>,
    },
}

#[derive(Subcommand, Debug)]
pub enum IntentionCommand {
    /// Add an intention in candidateActions.actions[].
    Add {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// Intention summary text.
        #[arg(long)]
        summary: String,
        /// Explicit id (default: generated i-...).
        #[arg(long)]
        id: Option<String>,
        /// Target kind (default: self).
        #[arg(long)]
        target_kind: Option<String>,
        /// Target id (default: current instance when target is self).
        #[arg(long)]
        target_id: Option<String>,
        /// Optional target label.
        #[arg(long)]
        target_label: Option<String>,
        /// Readiness state.
        #[arg(long, value_enum, default_value_t = IntentionReadiness::Waiting)]
        readiness: IntentionReadiness,
        /// Urgency in [0, 1].
        #[arg(long, allow_hyphen_values = true)]
        urgency: Option<f64>,
        /// Confidence in [0, 1].
        #[arg(long, allow_hyphen_values = true)]
        confidence: Option<f64>,
        /// Optional rationale text.
        #[arg(long)]
        rationale: Option<String>,
        /// Optional expiry in hours from commit time (>= 1).
        #[arg(long)]
        expires_in_hours: Option<u32>,
    },
    /// Retire an existing intention by id (sets status=retired, readiness=expired).
    Retire {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// The intention id to retire.
        id: String,
    },
    /// Hard-delete one or more intentions by id from candidateActions.actions[].
    Drop {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// Intention id(s) to remove.
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Remove retired, resolved, or expired intentions from candidateActions.actions[].
    Prune {
        #[arg(long, value_parser = crate::faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntentionReadiness {
    Waiting,
    Ready,
    Draft,
}

impl IntentionReadiness {
    fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Ready => "ready",
            Self::Draft => "draft",
        }
    }
}

pub fn run(settings: &Settings, command: PersonaCommand) -> Result<u8, Trouble> {
    match command {
        PersonaCommand::Get => persona_get(settings),
        PersonaCommand::Put { faculty, agent, session, expected_updated_at, file } => {
            persona_put(settings, faculty, agent, session, expected_updated_at, &file)
        }
        PersonaCommand::Seed => persona_seed(settings),
        PersonaCommand::Memory { command: MemoryCommand::Add(cli) } => memory_add(
            settings,
            cli.faculty,
            cli.agent,
            cli.session,
            MemoryAddArgs {
                summary: cli.summary,
                kind: cli.kind,
                id: cli.id,
                target_kind: cli.target_kind,
                target_id: cli.target_id,
                target_label: cli.target_label,
                tension: cli.tension,
                action_implication: cli.action_implication,
                claim: cli.claim,
                question: cli.question,
                importance: cli.importance,
                valence: cli.valence,
                tags: cli.tags,
            },
        ),
        PersonaCommand::Memory { command: MemoryCommand::Retire { faculty, agent, session, status, id } } => {
            memory_retire(settings, faculty, agent, session, status, id)
        }
        PersonaCommand::Memory { command: MemoryCommand::Drop { faculty, agent, session, ids } } => {
            memory_drop(settings, faculty, agent, session, ids)
        }
        PersonaCommand::Memory { command: MemoryCommand::Prune { faculty, agent, session, keep_short_term } } => {
            memory_prune(settings, faculty, agent, session, keep_short_term)
        }
        PersonaCommand::Bond { command: BondCommand::Update {
            faculty,
            agent,
            session,
            person,
            label,
            kind,
            custom_kind,
            summary,
            why,
            trust,
            tension,
            intensity,
            status,
        } } => bond_update(
            settings,
            faculty,
            agent,
            session,
            BondUpdateArgs { person, label, kind, custom_kind, summary, why, trust, tension, intensity, status },
        ),
        PersonaCommand::Mood { command: MoodCommand::Set {
            faculty,
            agent,
            session,
            feeling,
            value,
            source,
            clear_feeling,
            axis,
            activation,
            mean,
            plasticity,
        } } => mood_set(
            settings,
            faculty,
            agent,
            session,
            MoodSetArgs { feeling, value, source, clear_feeling, axis, activation, mean, plasticity },
        ),
        PersonaCommand::Intention { command: IntentionCommand::Add {
            faculty,
            agent,
            session,
            summary,
            id,
            target_kind,
            target_id,
            target_label,
            readiness,
            urgency,
            confidence,
            rationale,
            expires_in_hours,
        } } => intention_add(
            settings,
            faculty,
            agent,
            session,
            IntentionAddArgs {
                summary,
                id,
                target_kind,
                target_id,
                target_label,
                readiness,
                urgency,
                confidence,
                rationale,
                expires_in_hours,
            },
        ),
        PersonaCommand::Intention { command: IntentionCommand::Retire { faculty, agent, session, id } } => {
            intention_retire(settings, faculty, agent, session, id)
        }
        PersonaCommand::Intention { command: IntentionCommand::Drop { faculty, agent, session, ids } } => {
            intention_drop(settings, faculty, agent, session, ids)
        }
        PersonaCommand::Intention { command: IntentionCommand::Prune { faculty, agent, session } } => {
            intention_prune(settings, faculty, agent, session)
        }
    }
}

fn persona_get(settings: &Settings) -> Result<u8, Trouble> {
    match settings.client()?.persona_get().map_err(Trouble::from)? {
        HuginnMindResponse::Persona(Some(view)) => {
            say(serde_json::to_string_pretty(&view.value).map_err(|error| Trouble::Internal(error.to_string()))?);
            say(format_args!("updatedAt {} receipt {}", view.updated_at, view.receipt_id));
            Ok(0)
        }
        HuginnMindResponse::Persona(None) => {
            say("absent");
            Ok(1)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn persona_put_trouble(error: ClientError) -> Trouble {
    match error {
        ClientError::TooLarge { bytes, limit } => Trouble::TooLarge {
            bytes,
            limit,
            hint: Some(
                "run `huginn persona memory prune`, `huginn persona memory drop <id>...`, `huginn persona intention prune`, or `huginn persona intention drop <id>...` to shrink the persona state",
            ),
        },
        other => Trouble::from(other),
    }
}

fn persona_put(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    expected_updated_at: Option<String>,
    file: &str,
) -> Result<u8, Trouble> {
    let session = settings.session(session)?;
    let text = door::file_or_stdin(file)?;
    let state: Value = serde_json::from_str(&text)
        .map_err(|error| Trouble::invalid(format!("the persona document is not JSON: {error}")))?;
    if !state.is_object() {
        return Err(Trouble::invalid("the persona document is one JSON object, the whole gamecult.persona_state.v0"));
    }
    let provenance = PipelineProvenance { faculty, agent: Short(agent), session: Short(session), tool: Short(TOOL.to_string()), imported_from: None };
    match settings.client()?.persona_put(provenance, state, expected_updated_at).map_err(persona_put_trouble)? {
        HuginnMindResponse::PersonaPut(PersonaPutOutcome::Committed { receipt_id }) => {
            say(format_args!("Committed {receipt_id}"));
            Ok(0)
        }
        HuginnMindResponse::PersonaPut(PersonaPutOutcome::Refused(refusal)) | HuginnMindResponse::Refused(refusal) => {
            Ok(refused(&refusal))
        }
        other => Err(unexpected(&other)),
    }
}

fn stamp_after(now: DateTime<Utc>, stored: Option<&str>) -> DateTime<Utc> {
    let floor = stored
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&Utc) + Duration::milliseconds(1));
    floor.map_or(now, |floor| now.max(floor))
}

enum PersonaMutation {
    Commit(Option<String>),
    NoOp(String),
}

fn mutate_persona(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    mut mutator: impl FnMut(&Slug, &mut Value, DateTime<Utc>, &str) -> Result<Option<String>, Trouble>,
) -> Result<u8, Trouble> {
    try_mutate_persona(settings, faculty, agent, session, |instance, state, stamp_dt, stamp| {
        let item_id = mutator(instance, state, stamp_dt, stamp)?;
        Ok(PersonaMutation::Commit(item_id.map(|id| format!("id {id}"))))
    })
}

fn try_mutate_persona(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    mut mutator: impl FnMut(&Slug, &mut Value, DateTime<Utc>, &str) -> Result<PersonaMutation, Trouble>,
) -> Result<u8, Trouble> {
    let session = settings.session(session)?;
    let client = settings.client()?;
    let instance = client.instance().clone();
    for attempt in 0..CAS_ATTEMPTS {
        let view = match client.persona_get().map_err(Trouble::from)? {
            HuginnMindResponse::Persona(Some(view)) => view,
            HuginnMindResponse::Persona(None) => {
                say("absent");
                return Ok(1);
            }
            HuginnMindResponse::Refused(refusal) => return Ok(refused(&refusal)),
            other => return Err(unexpected(&other)),
        };
        let stamp_dt = stamp_after(Utc::now(), Some(&view.updated_at));
        let stamp = stamp_dt.to_rfc3339();
        let mut next = view.value;
        let extra_line = match mutator(&instance, &mut next, stamp_dt, &stamp)? {
            PersonaMutation::NoOp(message) => {
                say(message);
                return Ok(0);
            }
            PersonaMutation::Commit(extra_line) => extra_line,
        };
        next["updatedAt"] = json!(stamp);
        validate_document(&instance, &next)
            .map_err(|refusal| Trouble::invalid(format!("the persona document fails schema validation: {refusal:?}")))?;
        let provenance = PipelineProvenance {
            faculty,
            agent: Short(agent.clone()),
            session: Short(session.clone()),
            tool: Short(TOOL.to_string()),
            imported_from: None,
        };
        match client.persona_put(provenance, next, Some(view.updated_at)).map_err(persona_put_trouble)? {
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Committed { receipt_id }) => {
                say(format_args!("Committed {receipt_id}"));
                if let Some(line) = extra_line {
                    say(line);
                }
                return Ok(0);
            }
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Refused(MindRefusal::PersonaStale { .. }))
                if attempt + 1 < CAS_ATTEMPTS =>
            {
                continue;
            }
            HuginnMindResponse::PersonaPut(PersonaPutOutcome::Refused(refusal)) | HuginnMindResponse::Refused(refusal) => {
                return Ok(refused(&refusal));
            }
            other => return Err(unexpected(&other)),
        }
    }
    Err(Trouble::Internal("CAS retry loop exited unexpectedly".into()))
}

#[derive(Clone, Copy, Debug)]
enum BoundOrDelta {
    Absolute(f64),
    Delta(f64),
}

impl BoundOrDelta {
    fn apply(self, base: f64) -> f64 {
        match self {
            Self::Absolute(value) => value,
            Self::Delta(delta) => (base + delta).clamp(0.0, 1.0),
        }
    }
}

fn require_non_empty(flag: &str, text: &str) -> Result<String, Trouble> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(Trouble::invalid(format!("{flag} cannot be empty")));
    }
    Ok(trimmed.to_owned())
}

fn parse_unit(flag: &str, value: f64) -> Result<f64, Trouble> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(Trouble::invalid(format!("{flag} must be a finite number in 0..=1")));
    }
    Ok(value)
}

fn parse_bipolar(flag: &str, value: f64) -> Result<f64, Trouble> {
    if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
        return Err(Trouble::invalid(format!("{flag} must be a finite number in -1..=1")));
    }
    Ok(value)
}

fn parse_bound_or_delta(flag: &str, text: &str) -> Result<BoundOrDelta, Trouble> {
    let trimmed = text.trim();
    if trimmed.starts_with('+') || trimmed.starts_with('-') {
        let delta: f64 = trimmed
            .parse()
            .map_err(|_| Trouble::invalid(format!("{flag} must be a number in 0..=1 or a signed delta (+N/-N)")))?;
        if !delta.is_finite() {
            return Err(Trouble::invalid(format!("{flag} must be finite")));
        }
        Ok(BoundOrDelta::Delta(delta))
    } else {
        let value: f64 = trimmed
            .parse()
            .map_err(|_| Trouble::invalid(format!("{flag} must be a number in 0..=1 or a signed delta (+N/-N)")))?;
        Ok(BoundOrDelta::Absolute(parse_unit(flag, value)?))
    }
}

fn build_target(
    instance: &Slug,
    kind: Option<&str>,
    id: Option<&str>,
    label: Option<&str>,
) -> Result<Value, Trouble> {
    let (resolved_kind, resolved_id) = match (kind.map(str::trim), id.map(str::trim)) {
        (None, None) => ("self".to_owned(), instance.0.clone()),
        (Some(kind), Some(id)) => {
            if !TARGET_KINDS.contains(&kind) {
                return Err(Trouble::invalid(format!("--target-kind `{kind}` is not a valid target kind")));
            }
            if id.is_empty() {
                return Err(Trouble::invalid("--target-id cannot be empty"));
            }
            (kind.to_owned(), id.to_owned())
        }
        (Some("self"), None) => ("self".to_owned(), instance.0.clone()),
        (Some(_), None) => {
            return Err(Trouble::invalid("--target-id is required when --target-kind is given"));
        }
        (None, Some(_)) => {
            return Err(Trouble::invalid("--target-kind is required when --target-id is given"));
        }
    };
    let mut target = json!({ "kind": resolved_kind, "id": resolved_id });
    if let Some(label) = label {
        let label = require_non_empty("--target-label", label)?;
        target["label"] = json!(label);
    }
    Ok(target)
}

fn is_private_tag(tag: &str) -> bool {
    let lower = tag.trim().to_ascii_lowercase();
    lower == "private" || lower.starts_with("room:!")
}

fn validate_public_tags(tags: &[String]) -> Result<Vec<String>, Trouble> {
    let mut out = Vec::with_capacity(tags.len());
    for raw in tags {
        let tag = require_non_empty("--tag", raw)?;
        if is_private_tag(&tag) {
            return Err(Trouble::invalid(format!("tag `{tag}` is forbidden on public-Matrix persona entries")));
        }
        out.push(tag);
    }
    Ok(out)
}

fn array_mut<'a>(root: &'a mut Value, path: &[&str]) -> Result<&'a mut Vec<Value>, Trouble> {
    let label = path.join(".");
    let mut cursor = root;
    for key in path {
        cursor = cursor
            .get_mut(*key)
            .ok_or_else(|| Trouble::invalid(format!("stored persona document is missing `{label}`")))?;
    }
    cursor
        .as_array_mut()
        .ok_or_else(|| Trouble::invalid(format!("stored persona document field `{label}` is not an array")))
}

fn object_mut<'a>(root: &'a mut Value, path: &[&str]) -> Result<&'a mut Map<String, Value>, Trouble> {
    let label = path.join(".");
    let mut cursor = root;
    for key in path {
        cursor = cursor
            .get_mut(*key)
            .ok_or_else(|| Trouble::invalid(format!("stored persona document is missing `{label}`")))?;
    }
    cursor
        .as_object_mut()
        .ok_or_else(|| Trouble::invalid(format!("stored persona document field `{label}` is not an object")))
}

fn next_id(prefix: char, existing_ids: &BTreeSet<String>, stamp: DateTime<Utc>, seed: &str) -> String {
    let pid = std::process::id();
    let nanos = stamp.timestamp_nanos_opt().unwrap_or_else(|| stamp.timestamp_millis() * 1_000_000);
    for counter in 0u64.. {
        let mut hasher = Sha256::new();
        hasher.update([prefix as u8]);
        hasher.update(nanos.to_le_bytes());
        hasher.update(pid.to_le_bytes());
        hasher.update(counter.to_le_bytes());
        hasher.update(seed.as_bytes());
        let digest = hasher.finalize();
        let candidate = format!(
            "{prefix}-{:02x}{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3], digest[4]
        );
        if !existing_ids.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

struct MemoryAddArgs {
    summary: String,
    kind: MemoryKind,
    id: Option<String>,
    target_kind: Option<String>,
    target_id: Option<String>,
    target_label: Option<String>,
    tension: Option<String>,
    action_implication: Option<String>,
    claim: Option<String>,
    question: Option<String>,
    importance: Option<f64>,
    valence: Option<f64>,
    tags: Vec<String>,
}

fn memory_add(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    args: MemoryAddArgs,
) -> Result<u8, Trouble> {
    let summary = require_non_empty("--summary", &args.summary)?;
    let explicit_id = args.id.as_deref().map(|id| require_non_empty("--id", id)).transpose()?;
    let intensity = args.importance.map(|v| parse_unit("--importance", v)).transpose()?;
    let valence = args.valence.map(|v| parse_bipolar("--valence", v)).transpose()?;
    let tags = validate_public_tags(&args.tags)?;
    let tension = args.tension.as_deref().map(str::trim).unwrap_or_default().to_owned();
    let action_implication = args.action_implication.as_deref().map(str::trim).unwrap_or_default().to_owned();
    let claim = args.claim.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let question = args.question.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);

    // Pre-check target flags before hitting the wire.
    let target_kind = args.target_kind.as_deref();
    let target_id = args.target_id.as_deref();
    let target_label = args.target_label.as_deref();
    let _ = build_target(settings.client()?.instance(), target_kind, target_id, target_label)?;

    mutate_persona(settings, faculty, agent, session, |instance, state, stamp_dt, stamp| {
        let mut existing_ids = BTreeSet::new();
        for pool in ["shortTerm", "memories", "incubation"] {
            for item in array_mut(state, &["thoughtMemory", pool])?.iter() {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    existing_ids.insert(id.to_owned());
                }
            }
        }
        let (pool, prefix, status) = match args.kind {
            MemoryKind::ShortTerm => ("shortTerm", 'm', "active"),
            MemoryKind::Memory => ("memories", 'm', "crystallized"),
            MemoryKind::Incubation => ("incubation", 'w', "active"),
        };
        let id = match &explicit_id {
            Some(id) => {
                if existing_ids.contains(id) {
                    return Err(Trouble::invalid(format!("thoughtMemory already contains id `{id}`")));
                }
                id.clone()
            }
            None => next_id(prefix, &existing_ids, stamp_dt, &summary),
        };
        let target = build_target(instance, target_kind, target_id, target_label)?;
        let mut entry = json!({
            "id": id,
            "status": status,
            "target": target,
            "summary": summary,
            "tension": tension,
            "actionImplication": action_implication,
            "createdAt": stamp,
            "updatedAt": stamp,
        });
        if let Some(claim) = &claim {
            entry["claim"] = json!(claim);
        }
        if let Some(question) = &question {
            entry["question"] = json!(question);
        }
        if let Some(intensity) = intensity {
            entry["intensity"] = json!(intensity);
        }
        if let Some(valence) = valence {
            entry["valence"] = json!(valence);
        }
        if !tags.is_empty() {
            entry["tags"] = json!(tags);
        }
        array_mut(state, &["thoughtMemory", pool])?.push(entry);
        Ok(Some(id))
    })
}

fn memory_retire(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    status: RetireStatus,
    id: String,
) -> Result<u8, Trouble> {
    let id = require_non_empty("<id>", &id)?;
    mutate_persona(settings, faculty, agent, session, |_instance, state, _stamp_dt, stamp| {
        for pool in ["shortTerm", "memories", "incubation"] {
            let list = array_mut(state, &["thoughtMemory", pool])?;
            if let Some(pos) = list.iter().position(|entry| entry.get("id").and_then(Value::as_str) == Some(id.as_str())) {
                match status {
                    RetireStatus::Retired => {
                        let entry = &mut list[pos];
                        entry["status"] = json!("retired");
                        entry["updatedAt"] = json!(stamp);
                        entry["retiredAt"] = json!(stamp);
                    }
                    RetireStatus::Resolved => {
                        let entry = &mut list[pos];
                        entry["status"] = json!("resolved");
                        entry["updatedAt"] = json!(stamp);
                    }
                    RetireStatus::Crystallized => {
                        if pool == "memories" {
                            let entry = &mut list[pos];
                            entry["status"] = json!("crystallized");
                            entry["updatedAt"] = json!(stamp);
                        } else {
                            let mut entry = list.remove(pos);
                            entry["status"] = json!("crystallized");
                            entry["updatedAt"] = json!(stamp);
                            array_mut(state, &["thoughtMemory", "memories"])?.push(entry);
                        }
                    }
                }
                return Ok(None);
            }
        }
        Err(Trouble::invalid(format!("no thoughtMemory entry found with id `{id}`")))
    })
}

fn memory_drop(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    ids: Vec<String>,
) -> Result<u8, Trouble> {
    let mut wanted = BTreeSet::new();
    for raw in ids {
        wanted.insert(require_non_empty("<id>", &raw)?);
    }
    try_mutate_persona(settings, faculty, agent, session, |_instance, state, _stamp_dt, _stamp| {
        let mut found = BTreeSet::new();
        for pool in ["shortTerm", "memories", "incubation"] {
            for entry in array_mut(state, &["thoughtMemory", pool])?.iter() {
                if let Some(id) = entry.get("id").and_then(Value::as_str)
                    && wanted.contains(id)
                {
                    found.insert(id.to_owned());
                }
            }
        }
        for id in &wanted {
            if !found.contains(id) {
                return Err(Trouble::invalid(format!("no thoughtMemory entry found with id `{id}`")));
            }
        }
        let mut dropped = 0usize;
        for pool in ["shortTerm", "memories", "incubation"] {
            let list = array_mut(state, &["thoughtMemory", pool])?;
            let before = list.len();
            list.retain(|entry| {
                !entry
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| wanted.contains(id))
            });
            dropped += before - list.len();
        }
        Ok(PersonaMutation::Commit(Some(format!("Dropped {dropped}"))))
    })
}

fn is_prunable_status(entry: &Value) -> bool {
    matches!(
        entry.get("status").and_then(Value::as_str).map(str::trim),
        Some("retired" | "resolved")
    )
}

fn entry_timestamp(entry: &Value) -> Option<DateTime<Utc>> {
    for field in ["updatedAt", "createdAt"] {
        let raw = str_at(entry, &[field]);
        if !raw.is_empty()
            && let Ok(dt) = DateTime::parse_from_rfc3339(raw)
        {
            return Some(dt.with_timezone(&Utc));
        }
    }
    None
}

fn prune_memories(state: &mut Value, keep_short_term: Option<usize>) -> Result<(usize, usize, usize), Trouble> {
    let st_removed = {
        let short_term = array_mut(state, &["thoughtMemory", "shortTerm"])?;
        let before = short_term.len();
        short_term.retain(|entry| !is_prunable_status(entry));
        if let Some(keep) = keep_short_term
            && short_term.len() > keep
        {
            let excess = short_term.len() - keep;
            // Shield private / room:! entries from automatic cap eviction.
            let mut order: Vec<(Option<DateTime<Utc>>, usize)> = (0..short_term.len())
                .filter(|&idx| !is_private_entry(&short_term[idx]))
                .map(|idx| (entry_timestamp(&short_term[idx]), idx))
                .collect();
            order.sort();
            let drop_indices: BTreeSet<usize> =
                order.into_iter().take(excess).map(|(_, idx)| idx).collect();
            let mut idx = 0usize;
            short_term.retain(|_| {
                let keep_entry = !drop_indices.contains(&idx);
                idx += 1;
                keep_entry
            });
        }
        before - short_term.len()
    };
    let mem_removed = {
        let memories = array_mut(state, &["thoughtMemory", "memories"])?;
        let before = memories.len();
        memories.retain(|entry| !is_prunable_status(entry));
        before - memories.len()
    };
    let inc_removed = {
        let incubation = array_mut(state, &["thoughtMemory", "incubation"])?;
        let before = incubation.len();
        incubation.retain(|entry| !is_prunable_status(entry));
        before - incubation.len()
    };
    Ok((st_removed, mem_removed, inc_removed))
}

fn memory_prune(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    keep_short_term: Option<usize>,
) -> Result<u8, Trouble> {
    try_mutate_persona(settings, faculty, agent, session, |_instance, state, _stamp_dt, _stamp| {
        let (st_removed, mem_removed, inc_removed) = prune_memories(state, keep_short_term)?;
        let total = st_removed + mem_removed + inc_removed;
        if total == 0 {
            Ok(PersonaMutation::NoOp("Pruned 0".to_owned()))
        } else {
            Ok(PersonaMutation::Commit(Some(format!(
                "Pruned {total} (shortTerm={st_removed}, memories={mem_removed}, incubation={inc_removed})"
            ))))
        }
    })
}

struct BondUpdateArgs {
    person: String,
    label: Option<String>,
    kind: Option<String>,
    custom_kind: Option<String>,
    summary: Option<String>,
    why: Option<String>,
    trust: Option<String>,
    tension: Option<String>,
    intensity: Option<String>,
    status: Option<String>,
}

fn bond_update(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    args: BondUpdateArgs,
) -> Result<u8, Trouble> {
    let person = require_non_empty("--person", &args.person)?;
    let label = args.label.as_deref().map(|s| require_non_empty("--label", s)).transpose()?;
    let kind = args
        .kind
        .as_deref()
        .map(|s| {
            let trimmed = require_non_empty("--kind", s)?;
            if !RELATIONSHIP_KINDS.contains(&trimmed.as_str()) {
                return Err(Trouble::invalid(format!("--kind `{trimmed}` is not a valid relationshipKind")));
            }
            Ok(trimmed)
        })
        .transpose()?;
    let custom_kind = args.custom_kind.as_deref().map(|s| require_non_empty("--custom-kind", s)).transpose()?;
    if custom_kind.is_some() && matches!(kind.as_deref(), Some(k) if k != "custom") {
        return Err(Trouble::invalid("--custom-kind requires --kind custom"));
    }
    let summary = args.summary.as_deref().map(|s| require_non_empty("--summary", s)).transpose()?;
    let why = args.why.as_deref().map(|s| require_non_empty("--why", s)).transpose()?;
    if why.is_some() && summary.is_none() {
        return Err(Trouble::invalid("--why requires --summary"));
    }
    let trust = args.trust.as_deref().map(|s| parse_bound_or_delta("--trust", s)).transpose()?;
    let tension = args.tension.as_deref().map(|s| parse_bound_or_delta("--tension", s)).transpose()?;
    let intensity = args.intensity.as_deref().map(|s| parse_bound_or_delta("--intensity", s)).transpose()?;
    let status = args
        .status
        .as_deref()
        .map(|s| {
            let trimmed = require_non_empty("--status", s)?;
            if !THOUGHT_STATUSES.contains(&trimmed.as_str()) {
                return Err(Trouble::invalid(format!("--status `{trimmed}` is not a valid thoughtStatus")));
            }
            Ok(trimmed)
        })
        .transpose()?;

    if label.is_none()
        && kind.is_none()
        && custom_kind.is_none()
        && summary.is_none()
        && trust.is_none()
        && tension.is_none()
        && intensity.is_none()
        && status.is_none()
    {
        return Err(Trouble::invalid("bond update requires at least one field to update"));
    }

    mutate_persona(settings, faculty, agent, session, |instance, state, stamp_dt, stamp| {
        let bonds = array_mut(state, &["affect", "socialBonds"])?;
        let found = bonds.iter().position(|bond| {
            bond.pointer("/object/kind").and_then(Value::as_str) == Some("person")
                && bond.pointer("/object/id").and_then(Value::as_str) == Some(person.as_str())
        });
        if let Some(pos) = found {
            let bond = &mut bonds[pos];
            if let Some(label) = &label {
                bond["object"]["label"] = json!(label);
            }
            if let Some(kind) = &kind {
                bond["relationshipKind"] = json!(kind);
                if kind == "custom" {
                    if let Some(custom) = &custom_kind {
                        bond["customRelationshipKind"] = json!(custom);
                    } else if bond.get("customRelationshipKind").and_then(Value::as_str).is_none_or(str::is_empty) {
                        return Err(Trouble::invalid("--custom-kind is required when setting --kind custom"));
                    }
                } else if let Some(obj) = bond.as_object_mut() {
                    obj.remove("customRelationshipKind");
                }
            } else if let Some(custom) = &custom_kind {
                if bond.get("relationshipKind").and_then(Value::as_str) != Some("custom") {
                    return Err(Trouble::invalid("--custom-kind requires --kind custom or an existing custom bond"));
                }
                bond["customRelationshipKind"] = json!(custom);
            }
            if let Some(new_summary) = &summary {
                if let Some(why_text) = &why {
                    let prior_summary = bond.get("summary").and_then(Value::as_str).unwrap_or_default().to_owned();
                    let prior_updated = bond
                        .get("updatedAt")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(stamp)
                        .to_owned();
                    let bond_id = bond.get("id").and_then(Value::as_str).unwrap_or_default();
                    bond["lastEvidence"] = json!({
                        "id": format!("{bond_id}-e"),
                        "status": "retired",
                        "target": bond["object"].clone(),
                        "summary": prior_summary,
                        "claim": why_text,
                        "tension": "",
                        "actionImplication": "",
                        "createdAt": prior_updated,
                        "updatedAt": stamp,
                    });
                }
                bond["summary"] = json!(new_summary);
            }
            if let Some(trust_val) = trust {
                let current = bond.get("trust").and_then(Value::as_f64).unwrap_or(0.5);
                bond["trust"] = json!(trust_val.apply(current));
            }
            if let Some(tension_val) = tension {
                let current = bond.get("tension").and_then(Value::as_f64).unwrap_or(0.2);
                bond["tension"] = json!(tension_val.apply(current));
            }
            if let Some(intensity_val) = intensity {
                let current = bond.get("intensity").and_then(Value::as_f64).unwrap_or(0.5);
                bond["intensity"] = json!(intensity_val.apply(current));
            }
            if let Some(status_val) = &status {
                bond["status"] = json!(status_val);
            }
            bond["updatedAt"] = json!(stamp);
            let id = bond.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
            Ok(Some(id))
        } else {
            let new_summary = summary
                .as_ref()
                .ok_or_else(|| Trouble::invalid("--summary is required when creating a new bond"))?;
            if custom_kind.is_some() && kind.as_deref() != Some("custom") {
                return Err(Trouble::invalid("--custom-kind requires --kind custom when creating a new bond"));
            }
            let rel_kind = kind.as_deref().unwrap_or("unknown");
            if rel_kind == "custom" && custom_kind.is_none() {
                return Err(Trouble::invalid("--custom-kind is required when --kind is custom"));
            }
            let existing_ids: BTreeSet<String> = bonds
                .iter()
                .filter_map(|bond| bond.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect();
            let id = next_id('b', &existing_ids, stamp_dt, &person);
            let mut object = json!({ "kind": "person", "id": person });
            if let Some(label) = &label {
                object["label"] = json!(label);
            }
            let mut bond = json!({
                "id": id,
                "status": status.as_deref().unwrap_or("active"),
                "subject": { "kind": "self", "id": instance.0 },
                "object": object,
                "relationshipKind": rel_kind,
                "summary": new_summary,
                "trust": trust.map_or(0.5, |v| v.apply(0.5)),
                "tension": tension.map_or(0.2, |v| v.apply(0.2)),
                "intensity": intensity.map_or(0.5, |v| v.apply(0.5)),
                "updatedAt": stamp,
            });
            if let Some(custom) = &custom_kind {
                bond["customRelationshipKind"] = json!(custom);
            }
            bonds.push(bond);
            Ok(Some(id))
        }
    })
}

struct MoodSetArgs {
    feeling: Option<String>,
    value: Option<f64>,
    source: Option<String>,
    clear_feeling: Option<String>,
    axis: Option<String>,
    activation: Option<String>,
    mean: Option<f64>,
    plasticity: Option<f64>,
}

fn mood_set(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    args: MoodSetArgs,
) -> Result<u8, Trouble> {
    if args.feeling.is_none() && args.clear_feeling.is_none() && args.axis.is_none() {
        return Err(Trouble::invalid("mood set requires at least one of --feeling, --clear-feeling, or --axis"));
    }
    let feeling = match args.feeling {
        Some(raw) => {
            let name = require_non_empty("--feeling", &raw)?.to_lowercase();
            let val = args
                .value
                .ok_or_else(|| Trouble::invalid("--value is required with --feeling"))?;
            let val = parse_unit("--value", val)?;
            let source = args.source.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            Some((name, val, source))
        }
        None => {
            if args.value.is_some() || args.source.is_some() {
                return Err(Trouble::invalid("--value and --source require --feeling"));
            }
            None
        }
    };
    let clear_feeling = args
        .clear_feeling
        .as_deref()
        .map(|raw| require_non_empty("--clear-feeling", raw).map(|s| s.to_lowercase()))
        .transpose()?;
    let axis = match args.axis {
        Some(raw) => {
            let name = require_non_empty("--axis", &raw)?;
            let act_raw = args
                .activation
                .as_deref()
                .ok_or_else(|| Trouble::invalid("--activation is required with --axis"))?;
            let activation = parse_bound_or_delta("--activation", act_raw)?;
            let mean = args.mean.map(|v| parse_unit("--mean", v)).transpose()?;
            let plasticity = args.plasticity.map(|v| parse_unit("--plasticity", v)).transpose()?;
            Some((name, activation, mean, plasticity))
        }
        None => {
            if args.activation.is_some() || args.mean.is_some() || args.plasticity.is_some() {
                return Err(Trouble::invalid("--activation, --mean, and --plasticity require --axis"));
            }
            None
        }
    };

    mutate_persona(settings, faculty, agent, session, |_instance, state, _stamp_dt, stamp| {
        if let Some(clear_name) = &clear_feeling {
            let feelings = array_mut(state, &["affect", "moodDimensions"])?;
            feelings.retain(|entry| {
                entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(|n| n.trim().to_lowercase())
                    .as_deref()
                    != Some(clear_name.as_str())
            });
        }
        if let Some((name, val, source)) = &feeling {
            let feelings = array_mut(state, &["affect", "moodDimensions"])?;
            let mut entry = json!({
                "name": name,
                "value": val,
                "updatedAt": stamp,
            });
            if let Some(source) = source {
                entry["source"] = json!(source);
            }
            if let Some(pos) = feelings.iter().position(|held| {
                held.get("name")
                    .and_then(Value::as_str)
                    .map(|n| n.trim().to_lowercase())
                    .as_deref()
                    == Some(name.as_str())
            }) {
                feelings[pos] = entry;
            } else {
                feelings.push(entry);
            }
        }
        if let Some((axis_name, act, mean, plasticity)) = &axis {
            let situational = object_mut(state, &["activationProfile", "situationalState"])?;
            let existing = situational.get(axis_name.as_str()).and_then(Value::as_object);
            let prev_act = existing.and_then(|o| o.get("currentActivation")).and_then(Value::as_f64).unwrap_or(0.5);
            let prev_mean = existing.and_then(|o| o.get("mean")).and_then(Value::as_f64).unwrap_or(0.5);
            let prev_plasticity = existing.and_then(|o| o.get("plasticity")).and_then(Value::as_f64).unwrap_or(0.5);
            situational.insert(
                axis_name.clone(),
                json!({
                    "mean": mean.unwrap_or(prev_mean),
                    "plasticity": plasticity.unwrap_or(prev_plasticity),
                    "currentActivation": act.apply(prev_act),
                }),
            );
        }
        Ok(None)
    })
}

fn normalized_words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_lowercase).collect()
}

fn is_intention(action: &Value) -> bool {
    action.get("actionType").and_then(Value::as_str) == Some("custom")
        && action.get("customActionType").and_then(Value::as_str) == Some("intention")
}

struct IntentionAddArgs {
    summary: String,
    id: Option<String>,
    target_kind: Option<String>,
    target_id: Option<String>,
    target_label: Option<String>,
    readiness: IntentionReadiness,
    urgency: Option<f64>,
    confidence: Option<f64>,
    rationale: Option<String>,
    expires_in_hours: Option<u32>,
}

fn intention_add(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    args: IntentionAddArgs,
) -> Result<u8, Trouble> {
    let summary = require_non_empty("--summary", &args.summary)?;
    let explicit_id = args.id.as_deref().map(|id| require_non_empty("--id", id)).transpose()?;
    let urgency = args.urgency.map(|v| parse_unit("--urgency", v)).transpose()?;
    let confidence = args.confidence.map(|v| parse_unit("--confidence", v)).transpose()?;
    let rationale = args.rationale.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    if let Some(hours) = args.expires_in_hours {
        if hours == 0 {
            return Err(Trouble::invalid("--expires-in-hours must be at least 1"));
        }
        if Utc::now().checked_add_signed(Duration::hours(i64::from(hours))).is_none() {
            return Err(Trouble::invalid("--expires-in-hours is out of date range"));
        }
    }
    let target_kind = args.target_kind.as_deref();
    let target_id = args.target_id.as_deref();
    let target_label = args.target_label.as_deref();
    let _ = build_target(settings.client()?.instance(), target_kind, target_id, target_label)?;

    let wanted_words = normalized_words(&summary);
    mutate_persona(settings, faculty, agent, session, |instance, state, stamp_dt, stamp| {
        let expires_at = args
            .expires_in_hours
            .map(|hours| {
                stamp_dt
                    .checked_add_signed(Duration::hours(i64::from(hours)))
                    .map(|dt| dt.to_rfc3339())
                    .ok_or_else(|| Trouble::invalid("--expires-in-hours is out of date range"))
            })
            .transpose()?;
        let actions = array_mut(state, &["candidateActions", "actions"])?;
        let now = Utc::now();
        if actions.iter().any(|action| {
            is_intention(action)
                && action.get("status").and_then(Value::as_str) == Some("active")
                && !is_expired_action(action, now)
                && normalized_words(action.get("summary").and_then(Value::as_str).unwrap_or_default()) == wanted_words
        }) {
            return Err(Trouble::invalid("an active intention with the same summary already exists"));
        }
        let existing_ids: BTreeSet<String> = actions
            .iter()
            .filter_map(|action| action.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let id = match &explicit_id {
            Some(id) => {
                if existing_ids.contains(id) {
                    return Err(Trouble::invalid(format!("candidateActions.actions already contains id `{id}`")));
                }
                id.clone()
            }
            None => next_id('i', &existing_ids, stamp_dt, &summary),
        };
        let target = build_target(instance, target_kind, target_id, target_label)?;
        let mut entry = json!({
            "id": id,
            "status": "active",
            "actionType": "custom",
            "customActionType": "intention",
            "readiness": args.readiness.as_str(),
            "riskLevel": "low",
            "target": target,
            "summary": summary,
            "urgency": urgency.unwrap_or(0.5),
            "createdAt": stamp,
            "updatedAt": stamp,
        });
        if let Some(confidence) = confidence {
            entry["confidence"] = json!(confidence);
        }
        if let Some(rationale) = &rationale {
            entry["rationale"] = json!(rationale);
        }
        if let Some(expires_at) = &expires_at {
            entry["expiresAt"] = json!(expires_at);
        }
        actions.push(entry);
        Ok(Some(id))
    })
}

fn intention_retire(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    id: String,
) -> Result<u8, Trouble> {
    let id = require_non_empty("<id>", &id)?;
    mutate_persona(settings, faculty, agent, session, |_instance, state, _stamp_dt, stamp| {
        let actions = array_mut(state, &["candidateActions", "actions"])?;
        let Some(action) = actions.iter_mut().find(|action| {
            action.get("id").and_then(Value::as_str) == Some(id.as_str()) && is_intention(action)
        }) else {
            return Err(Trouble::invalid(format!("no intention found with id `{id}`")));
        };
        action["status"] = json!("retired");
        action["readiness"] = json!("expired");
        action["updatedAt"] = json!(stamp);
        Ok(None)
    })
}

fn intention_drop(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    ids: Vec<String>,
) -> Result<u8, Trouble> {
    let mut wanted = BTreeSet::new();
    for raw in ids {
        wanted.insert(require_non_empty("<id>", &raw)?);
    }
    try_mutate_persona(settings, faculty, agent, session, |_instance, state, _stamp_dt, _stamp| {
        let actions = array_mut(state, &["candidateActions", "actions"])?;
        let mut found = BTreeSet::new();
        for action in actions.iter() {
            if is_intention(action)
                && let Some(id) = action.get("id").and_then(Value::as_str)
                && wanted.contains(id)
            {
                found.insert(id.to_owned());
            }
        }
        for id in &wanted {
            if !found.contains(id) {
                return Err(Trouble::invalid(format!("no intention found with id `{id}`")));
            }
        }
        let before = actions.len();
        actions.retain(|action| {
            !(is_intention(action)
                && action
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| wanted.contains(id)))
        });
        let dropped = before - actions.len();
        Ok(PersonaMutation::Commit(Some(format!("Dropped {dropped}"))))
    })
}

fn is_prunable_intention(action: &Value, now: DateTime<Utc>) -> bool {
    is_intention(action) && (is_prunable_status(action) || is_expired_action(action, now))
}

fn intention_prune(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
) -> Result<u8, Trouble> {
    try_mutate_persona(settings, faculty, agent, session, |_instance, state, _stamp_dt, _stamp| {
        let now = Utc::now();
        let actions = array_mut(state, &["candidateActions", "actions"])?;
        let before = actions.len();
        actions.retain(|action| !is_prunable_intention(action, now));
        let pruned = before - actions.len();
        if pruned == 0 {
            Ok(PersonaMutation::NoOp("Pruned 0".to_owned()))
        } else {
            Ok(PersonaMutation::Commit(Some(format!("Pruned {pruned}"))))
        }
    })
}

/// Legacy Persona State Standard privacy predicate (`select.rs:1818-1831`):
/// true when `extensions.privacy == "private"`, a `"private"` tag is present,
/// or any tag starts with `"room:!"` (DM room), matched ASCII case-insensitively after trimming.
pub(crate) fn is_private_entry(item: &Value) -> bool {
    if item
        .pointer("/extensions/privacy")
        .and_then(Value::as_str)
        .is_some_and(|privacy| privacy.trim().eq_ignore_ascii_case("private"))
    {
        return true;
    }
    item.get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| tags.iter().filter_map(Value::as_str).any(is_private_tag))
}

fn is_live_entry(item: &Value) -> bool {
    !matches!(
        item.get("status").and_then(Value::as_str).map(str::trim),
        Some("retired" | "resolved" | "cooled")
    )
}

fn is_expired_action(action: &Value, now: DateTime<Utc>) -> bool {
    if str_at(action, &["readiness"]) == "expired" {
        return true;
    }
    let expires_at = str_at(action, &["expiresAt"]);
    !expires_at.is_empty()
        && DateTime::parse_from_rfc3339(expires_at).is_ok_and(|at| at.with_timezone(&Utc) <= now)
}

fn persona_seed(settings: &Settings) -> Result<u8, Trouble> {
    match settings.client()?.persona_get().map_err(Trouble::from)? {
        HuginnMindResponse::Persona(Some(view)) => {
            let rendered = render_seed(&view.value, &view.updated_at, &view.receipt_id);
            let _ = std::io::Write::write_all(&mut std::io::stdout(), rendered.as_bytes());
            Ok(0)
        }
        HuginnMindResponse::Persona(None) => {
            say("absent");
            Ok(1)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn str_at<'a>(value: &'a Value, path: &[&str]) -> &'a str {
    path.iter()
        .try_fold(value, |cursor, key| cursor.get(*key))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

fn num_at(value: &Value, path: &[&str]) -> Option<f64> {
    path.iter().try_fold(value, |cursor, key| cursor.get(*key)).and_then(Value::as_f64)
}

fn slice_at<'a>(value: &'a Value, path: &[&str]) -> &'a [Value] {
    path.iter()
        .try_fold(value, |cursor, key| cursor.get(*key))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_target(target: &Value) -> String {
    let kind = str_at(target, &["kind"]);
    let id = str_at(target, &["id"]);
    let label = str_at(target, &["label"]);
    if kind.is_empty() && id.is_empty() {
        return String::new();
    }
    if label.is_empty() {
        format!("{kind}:{id}")
    } else {
        format!("{kind}:{id} ({})", one_line(label))
    }
}

fn render_thought_lines(out: &mut String, heading: &str, items: &[Value]) {
    let live_public: Vec<&Value> = items
        .iter()
        .filter(|item| !is_private_entry(item) && is_live_entry(item))
        .collect();
    if live_public.is_empty() {
        return;
    }
    let _ = writeln!(out, "{heading}:");
    for item in live_public {
        let id = str_at(item, &["id"]);
        let status = str_at(item, &["status"]);
        let summary = one_line(str_at(item, &["summary"]));
        let target = format_target(&item["target"]);
        let _ = write!(out, "- [{id}] ({status}");
        if !target.is_empty() {
            let _ = write!(out, ", {target}");
        }
        let _ = write!(out, "): {summary}");
        let claim = one_line(str_at(item, &["claim"]));
        if !claim.is_empty() {
            let _ = write!(out, " | claim: {claim}");
        }
        let question = one_line(str_at(item, &["question"]));
        if !question.is_empty() {
            let _ = write!(out, " | question: {question}");
        }
        let tension = one_line(str_at(item, &["tension"]));
        if !tension.is_empty() {
            let _ = write!(out, " | tension: {tension}");
        }
        let action = one_line(str_at(item, &["actionImplication"]));
        if !action.is_empty() {
            let _ = write!(out, " | action: {action}");
        }
        let _ = writeln!(out);
    }
}

pub(crate) fn render_seed(state: &Value, updated_at: &str, receipt_id: &str) -> String {
    render_seed_at(state, updated_at, receipt_id, Utc::now())
}

fn render_seed_at(state: &Value, updated_at: &str, receipt_id: &str, now: DateTime<Utc>) -> String {
    let mut out = String::new();
    let persona_id = str_at(state, &["personaId"]);
    let public_name = one_line(str_at(state, &["publicName"]));
    let pronouns = one_line(str_at(state, &["presentation", "pronouns"]));
    if pronouns.is_empty() {
        let _ = writeln!(out, "Persona: {public_name} ({persona_id})");
    } else {
        let _ = writeln!(out, "Persona: {public_name} ({persona_id}) [{pronouns}]");
    }
    let description = one_line(str_at(state, &["publicDescription"]));
    if !description.is_empty() {
        let _ = writeln!(out, "Description: {description}");
    }
    let voice = one_line(str_at(state, &["presentation", "voiceSummary"]));
    if !voice.is_empty() {
        let _ = writeln!(out, "Voice: {voice}");
    }
    let jurisdiction = one_line(str_at(state, &["presentation", "jurisdiction"]));
    if !jurisdiction.is_empty() {
        let _ = writeln!(out, "Jurisdiction: {jurisdiction}");
    }
    if let Some(home) = state.pointer("/presentation/homeContext") {
        let formatted = format_target(home);
        if !formatted.is_empty() {
            let _ = writeln!(out, "Home: {formatted}");
        }
    }
    let handles: Vec<String> = slice_at(state, &["presentation", "publicHandles"])
        .iter()
        .filter_map(|handle| {
            let sys = one_line(str_at(handle, &["system"]));
            let h = one_line(str_at(handle, &["handle"]));
            (!sys.is_empty() && !h.is_empty()).then(|| format!("{sys}:{h}"))
        })
        .collect();
    if !handles.is_empty() {
        let _ = writeln!(out, "Handles: {}", handles.join(", "));
    }

    // Values (`select.rs:801`: filter by !is_private_entry defensively)
    let values: Vec<&Value> = slice_at(state, &["values"])
        .iter()
        .filter(|value| !is_private_entry(value))
        .collect();
    if !values.is_empty() {
        let _ = writeln!(out, "Values:");
        for val in values {
            let id = str_at(val, &["id"]);
            let label = one_line(str_at(val, &["label"]));
            let summary = one_line(str_at(val, &["summary"]));
            let prio = num_at(val, &["priority"]).unwrap_or(0.5);
            if summary.is_empty() {
                let _ = writeln!(out, "- [{id}] {label} (priority {prio:.2})");
            } else {
                let _ = writeln!(out, "- [{id}] {label} (priority {prio:.2}): {summary}");
            }
        }
    }

    // Embodiment (senses & actuators)
    let senses: Vec<&Value> = slice_at(state, &["embodiment", "senses"])
        .iter()
        .filter(|item| !is_private_entry(item) && is_live_entry(item))
        .collect();
    let actuators: Vec<&Value> = slice_at(state, &["embodiment", "actuators"])
        .iter()
        .filter(|item| !is_private_entry(item) && is_live_entry(item))
        .collect();
    if !senses.is_empty() || !actuators.is_empty() {
        let _ = writeln!(out, "Embodiment:");
        for (kind, items) in [("sense", senses), ("actuator", actuators)] {
            for item in items {
                let id = str_at(item, &["id"]);
                let label = one_line(str_at(item, &["label"]));
                let summary = one_line(str_at(item, &["summary"]));
                let lacks = one_line(str_at(item, &["lacks"]));
                let _ = write!(out, "- {kind} [{id}] {label}: {summary}");
                if !lacks.is_empty() {
                    let _ = write!(out, " (lacks: {lacks})");
                }
                let _ = writeln!(out);
            }
        }
    }

    // Activation profile & mood dimensions & social biases
    let trait_sections = [
        ("situationalState", "Situational State"),
        ("stableDispositions", "Stable Dispositions"),
        ("behavioralDimensions", "Behavioral Dimensions"),
        ("presentationStrategy", "Presentation Strategy"),
        ("voiceStyle", "Voice Style"),
        ("underlyingOrganization", "Underlying Organization"),
    ];
    for (field, heading) in trait_sections {
        if let Some(map) = state.pointer(&format!("/activationProfile/{field}")).and_then(Value::as_object)
            && !map.is_empty()
        {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let _ = writeln!(out, "{heading}:");
            for key in keys {
                let vec = &map[key];
                let act = num_at(vec, &["currentActivation"]).unwrap_or(0.5);
                let mean = num_at(vec, &["mean"]).unwrap_or(0.5);
                let plast = num_at(vec, &["plasticity"]).unwrap_or(0.5);
                let _ = writeln!(out, "- {key}: activation={act:.2} mean={mean:.2} plasticity={plast:.2}");
            }
        }
    }

    let moods: Vec<&Value> = slice_at(state, &["affect", "moodDimensions"])
        .iter()
        .filter(|item| !is_private_entry(item))
        .collect();
    if !moods.is_empty() {
        let _ = writeln!(out, "Mood Dimensions:");
        for item in moods {
            let name = one_line(str_at(item, &["name"]));
            let value = num_at(item, &["value"]).unwrap_or(0.0);
            let source = one_line(str_at(item, &["source"]));
            if source.is_empty() {
                let _ = writeln!(out, "- {name}: {value:.2}");
            } else {
                let _ = writeln!(out, "- {name}: {value:.2} (source: {source})");
            }
        }
    }

    let biases: Vec<&Value> = slice_at(state, &["affect", "socialBiases"])
        .iter()
        .filter(|item| !is_private_entry(item))
        .collect();
    if !biases.is_empty() {
        let _ = writeln!(out, "Social Biases:");
        for item in biases {
            let name = one_line(str_at(item, &["name"]));
            let value = num_at(item, &["value"]).unwrap_or(0.0);
            let summary = one_line(str_at(item, &["summary"]));
            let pull = one_line(str_at(item, &["behavioralPull"]));
            let _ = writeln!(out, "- {name} ({value:.2}): {summary} [pull: {pull}]");
        }
    }

    // Social bonds
    let bonds: Vec<&Value> = slice_at(state, &["affect", "socialBonds"])
        .iter()
        .filter(|item| !is_private_entry(item) && is_live_entry(item))
        .collect();
    if !bonds.is_empty() {
        let _ = writeln!(out, "Social Bonds:");
        for bond in bonds {
            let id = str_at(bond, &["id"]);
            let person_id = str_at(bond, &["object", "id"]);
            let label = one_line(str_at(bond, &["object", "label"]));
            let rel = match str_at(bond, &["relationshipKind"]) {
                "custom" => {
                    let custom = one_line(str_at(bond, &["customRelationshipKind"]));
                    if custom.is_empty() { "custom".to_owned() } else { custom }
                }
                other => other.to_owned(),
            };
            let trust = num_at(bond, &["trust"]).unwrap_or(0.5);
            let tension = num_at(bond, &["tension"]).unwrap_or(0.2);
            let summary = one_line(str_at(bond, &["summary"]));
            let who = if label.is_empty() { person_id.to_owned() } else { format!("{label} ({person_id})") };
            let _ = write!(out, "- [{id}] {who} [{rel}] trust={trust:.2} tension={tension:.2}");
            if let Some(intensity) = num_at(bond, &["intensity"]) {
                let _ = write!(out, " intensity={intensity:.2}");
            }
            let _ = write!(out, ": {summary}");
            if let Some(ev) = bond.get("lastEvidence").filter(|ev| !is_private_entry(ev)) {
                let claim = one_line(str_at(ev, &["claim"]));
                let ev_summary = one_line(str_at(ev, &["summary"]));
                if !claim.is_empty() || !ev_summary.is_empty() {
                    let _ = write!(out, " | lastEvidence: {claim} (was: {ev_summary})");
                }
            }
            let _ = writeln!(out);
        }
    }

    // Status reads
    let reads: Vec<&Value> = slice_at(state, &["affect", "statusReads"])
        .iter()
        .filter(|item| !is_private_entry(item) && is_live_entry(item))
        .collect();
    if !reads.is_empty() {
        let _ = writeln!(out, "Status Reads:");
        for read in reads {
            let id = str_at(read, &["id"]);
            let target = format_target(&read["target"]);
            let kind = match str_at(read, &["statusKind"]) {
                "custom" => {
                    let custom = one_line(str_at(read, &["customStatusKind"]));
                    if custom.is_empty() { "custom".to_owned() } else { custom }
                }
                other => other.to_owned(),
            };
            let conf = num_at(read, &["confidence"]).unwrap_or(0.5);
            let summary = one_line(str_at(read, &["summary"]));
            let _ = write!(out, "- [{id}] {target} [{kind}, conf={conf:.2}]: {summary}");
            if let Some(ev) = read.get("lastEvidence").filter(|ev| !is_private_entry(ev)) {
                let claim = one_line(str_at(ev, &["claim"]));
                let ev_summary = one_line(str_at(ev, &["summary"]));
                if !claim.is_empty() || !ev_summary.is_empty() {
                    let _ = write!(out, " | lastEvidence: {claim} (was: {ev_summary})");
                }
            }
            let _ = writeln!(out);
        }
    }

    // Doctrine stances
    let stances: Vec<&Value> = slice_at(state, &["affect", "doctrineStances"])
        .iter()
        .filter(|item| !is_private_entry(item) && is_live_entry(item))
        .collect();
    if !stances.is_empty() {
        let _ = writeln!(out, "Doctrine Stances:");
        for stance in stances {
            let id = str_at(stance, &["id"]);
            let kind = match str_at(stance, &["stanceKind"]) {
                "custom" => {
                    let custom = one_line(str_at(stance, &["customStanceKind"]));
                    if custom.is_empty() { "custom".to_owned() } else { custom }
                }
                other => other.to_owned(),
            };
            let principle = one_line(str_at(stance, &["principle"]));
            let summary = one_line(str_at(stance, &["summary"]));
            let _ = writeln!(out, "- [{id}] ({kind}) {principle}: {summary}");
        }
    }

    render_thought_lines(&mut out, "Needs", slice_at(state, &["affect", "needs"]));
    render_thought_lines(&mut out, "Pressures", slice_at(state, &["agencyPressure", "pressures"]));
    render_thought_lines(&mut out, "Short-Term Thoughts", slice_at(state, &["thoughtMemory", "shortTerm"]));
    render_thought_lines(&mut out, "Memories", slice_at(state, &["thoughtMemory", "memories"]));
    render_thought_lines(&mut out, "Incubation", slice_at(state, &["thoughtMemory", "incubation"]));

    // Candidate actions / intentions
    let actions: Vec<&Value> = slice_at(state, &["candidateActions", "actions"])
        .iter()
        .filter(|item| !is_private_entry(item) && is_live_entry(item) && !is_expired_action(item, now))
        .collect();
    if !actions.is_empty() {
        let _ = writeln!(out, "Intentions & Candidate Actions:");
        for action in actions {
            let id = str_at(action, &["id"]);
            let readiness = str_at(action, &["readiness"]);
            let kind = match str_at(action, &["actionType"]) {
                "custom" => {
                    let custom = one_line(str_at(action, &["customActionType"]));
                    if custom.is_empty() { "custom".to_owned() } else { custom }
                }
                other => other.to_owned(),
            };
            let summary = one_line(str_at(action, &["summary"]));
            let target = format_target(&action["target"]);
            let _ = write!(out, "- [{id}] ({kind}, {readiness}");
            if !target.is_empty() {
                let _ = write!(out, ", {target}");
            }
            let _ = write!(out, "): {summary}");
            let rationale = one_line(str_at(action, &["rationale"]));
            if !rationale.is_empty() {
                let _ = write!(out, " | rationale: {rationale}");
            }
            let ev_summaries: Vec<String> = slice_at(action, &["evidence"])
                .iter()
                .filter(|ev| !is_private_entry(ev))
                .map(|ev| one_line(str_at(ev, &["summary"])))
                .filter(|s| !s.is_empty())
                .collect();
            if !ev_summaries.is_empty() {
                let _ = write!(out, " | evidence: {}", ev_summaries.join("; "));
            }
            let _ = writeln!(out);
        }
    }

    let _ = writeln!(out, "updatedAt {updated_at} receipt {receipt_id}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_private_entry_matches_persona_state_standard() {
        assert!(!is_private_entry(&json!({ "id": "m1", "tags": ["about:meta", "room:#swarm:gamecult.org", "Room:#swarm:gamecult.org"], "extensions": { "privacy": "public" } })));
        assert!(is_private_entry(&json!({ "id": "m2", "extensions": { "privacy": "private" } })));
        assert!(is_private_entry(&json!({ "id": "m2b", "extensions": { "privacy": " Private " } })));
        assert!(is_private_entry(&json!({ "id": "m3", "tags": ["private"] })));
        assert!(is_private_entry(&json!({ "id": "m3b", "tags": [" Private "] })));
        assert!(is_private_entry(&json!({ "id": "m4", "tags": ["room:!abc:gamecult.org"] })));
        assert!(is_private_entry(&json!({ "id": "m4b", "tags": [" Room:!abc:gamecult.org "] })));
    }

    #[test]
    fn stamp_after_advances_past_future_stored_timestamp() {
        let now = DateTime::parse_from_rfc3339("2026-12-06T00:00:00Z").unwrap().with_timezone(&Utc);
        let stored = "2099-01-01T00:00:00Z";
        let stamped = stamp_after(now, Some(stored));
        assert!(stamped > DateTime::parse_from_rfc3339(stored).unwrap().with_timezone(&Utc));
    }

    #[test]
    fn render_seed_strips_all_legacy_private_and_retired_surfaces() {
        let doc = json!({
            "personaId": "eureka",
            "publicName": "Eureka",
            "publicDescription": "Public description",
            "presentation": { "pronouns": "she/her", "voiceSummary": "clear and dry" },
            "privateNotes": ["SECRET-PRIVATE-NOTE"],
            "values": [
                { "id": "v1", "label": "Coherence", "priority": 0.9, "summary": "Public value" },
                { "id": "v2", "label": "Hidden", "priority": 0.1, "summary": "SECRET-VALUE", "tags": ["private"] }
            ],
            "activationProfile": {
                "underlyingOrganization": {}, "stableDispositions": {}, "behavioralDimensions": {},
                "presentationStrategy": {}, "voiceStyle": {}, "situationalState": {
                    "valence": { "mean": 0.5, "plasticity": 0.3, "currentActivation": 0.6 }
                }
            },
            "thoughtMemory": {
                "shortTerm": [
                    { "id": "st1", "status": "active", "target": { "kind": "self", "id": "eureka" }, "summary": "Public short term" },
                    { "id": "st2", "status": "active", "target": { "kind": "self", "id": "eureka" }, "summary": "SECRET-EXT", "extensions": { "privacy": "private" } },
                    { "id": "st3", "status": "retired", "target": { "kind": "self", "id": "eureka" }, "summary": "RETIRED-ST" }
                ],
                "memories": [
                    { "id": "mem1", "status": "crystallized", "target": { "kind": "self", "id": "eureka" }, "summary": "Public memory" },
                    { "id": "mem2", "status": "crystallized", "target": { "kind": "self", "id": "eureka" }, "summary": "SECRET-DM", "tags": ["room:!dm:gamecult.org"] }
                ],
                "incubation": [
                    { "id": "inc1", "status": "resolved", "target": { "kind": "self", "id": "eureka" }, "summary": "RESOLVED-INC" },
                    { "id": "inc2", "status": "active", "target": { "kind": "self", "id": "eureka" }, "summary": "SECRET-INC-PRIV", "tags": ["Private"] }
                ]
            },
            "agencyPressure": {
                "pressures": [
                    { "id": "p1", "status": "active", "target": { "kind": "self", "id": "eureka" }, "summary": "SECRET-PRESSURE", "tags": ["private"] }
                ]
            },
            "candidateActions": {
                "actions": [
                    {
                        "id": "i1", "status": "active", "actionType": "custom", "customActionType": "intention",
                        "readiness": "waiting", "riskLevel": "low", "target": { "kind": "self", "id": "eureka" },
                        "summary": "Public intention",
                        "evidence": [
                            { "id": "ev1", "summary": "Public evidence" },
                            { "id": "ev2", "summary": "SECRET-EVIDENCE", "extensions": { "privacy": "private" } }
                        ]
                    }
                ]
            },
            "voidbotProjection": {
                "candidateInterventions": [
                    { "id": "vb1", "status": "active", "actionType": "speak", "readiness": "ready", "riskLevel": "low", "target": { "kind": "self", "id": "eureka" }, "summary": "SECRET-VOIDBOT" }
                ]
            },
            "affect": {
                "needs": [],
                "socialBonds": [
                    {
                        "id": "b1", "status": "active", "subject": { "kind": "self", "id": "eureka" },
                        "object": { "kind": "person", "id": "meta", "label": "Meta" },
                        "relationshipKind": "collaborator", "summary": "Public bond", "trust": 0.9, "tension": 0.1,
                        "lastEvidence": { "id": "b1-e", "status": "retired", "summary": "SECRET-LAST-EV", "claim": "SECRET-CLAIM", "tags": ["room:!secret:gamecult.org"] }
                    }
                ],
                "statusReads": [],
                "moodDimensions": [{ "name": "curious", "value": 0.7 }],
                "socialBiases": [],
                "doctrineStances": []
            },
            "embodiment": {
                "senses": [{ "id": "s1", "status": "active", "label": "Matrix", "summary": "Public sense" }],
                "actuators": [{ "id": "a1", "status": "active", "label": "DM", "summary": "SECRET-ACTUATOR", "tags": ["private"] }]
            }
        });
        let rendered = render_seed(&doc, "2026-12-06T00:00:00Z", "mind-commit-1");
        for public_text in ["Public description", "Public value", "Public short term", "Public memory", "Public intention", "Public evidence", "Public bond", "Public sense", "curious", "updatedAt 2026-12-06T00:00:00Z receipt mind-commit-1"] {
            assert!(rendered.contains(public_text), "missing `{public_text}` in:\n{rendered}");
        }
        for forbidden in ["SECRET-PRIVATE-NOTE", "SECRET-VALUE", "SECRET-EXT", "RETIRED-ST", "SECRET-DM", "RESOLVED-INC", "SECRET-INC-PRIV", "SECRET-PRESSURE", "SECRET-EVIDENCE", "SECRET-VOIDBOT", "SECRET-LAST-EV", "SECRET-CLAIM", "SECRET-ACTUATOR"] {
            assert!(!rendered.contains(forbidden), "leaked `{forbidden}` in:\n{rendered}");
        }
    }

    #[test]
    fn render_seed_exercises_optional_fields_and_empty_omissions() {
        let rich = json!({
            "personaId": "eureka",
            "publicName": "Eureka",
            "presentation": {
                "voiceSummary": "clear and dry",
                "jurisdiction": "GameCult",
                "homeContext": { "kind": "room", "id": "#swarm:gamecult.org", "label": "Swarm" },
                "publicHandles": [
                    { "system": "matrix", "handle": "@eureka:gamecult.org" },
                    { "system": "", "handle": "SKIP-NO-SYS" },
                    { "system": "SKIP-NO-HANDLE", "handle": "" }
                ]
            },
            "activationProfile": {
                "underlyingOrganization": {},
                "stableDispositions": {},
                "behavioralDimensions": {},
                "presentationStrategy": {},
                "voiceStyle": {},
                "situationalState": {
                    "valence": { "mean": 0.5, "plasticity": 0.3, "currentActivation": 0.6 }
                }
            },
            "thoughtMemory": {
                "shortTerm": [
                    {
                        "id": "st-full",
                        "status": "active",
                        "target": { "kind": "self", "id": "eureka" },
                        "summary": "Full thought",
                        "claim": "Claim A",
                        "question": "Question A",
                        "tension": "Tension A",
                        "actionImplication": "Action A"
                    },
                    {
                        "id": "st-bare",
                        "status": "active",
                        "target": {},
                        "summary": "Bare thought"
                    },
                    {
                        "id": "st-kind-only",
                        "status": "active",
                        "target": { "kind": "room", "id": "" },
                        "summary": "Kind-only target"
                    }
                ]
            },
            "embodiment": {
                "senses": [
                    { "id": "s1", "status": "active", "label": "Matrix", "summary": "Reads rooms", "lacks": "audio" }
                ],
                "actuators": [
                    { "id": "a1", "status": "active", "label": "Mouth", "summary": "Speaks" }
                ]
            },
            "affect": {
                "socialBonds": [
                    {
                        "id": "b-claim", "status": "active",
                        "object": { "kind": "person", "id": "p1" },
                        "relationshipKind": "ally", "summary": "Bond 1",
                        "lastEvidence": { "claim": "Claim only" }
                    },
                    {
                        "id": "b-sum", "status": "active",
                        "object": { "kind": "person", "id": "p2" },
                        "relationshipKind": "ally", "summary": "Bond 2",
                        "lastEvidence": { "summary": "Summary only" }
                    },
                    {
                        "id": "b-empty-ev", "status": "active",
                        "object": { "kind": "person", "id": "p3" },
                        "relationshipKind": "ally", "summary": "Bond 3",
                        "lastEvidence": { "claim": "", "summary": "" }
                    }
                ],
                "statusReads": [
                    {
                        "id": "sr-priv-ev", "status": "active",
                        "target": { "kind": "person", "id": "p1" },
                        "statusKind": "trust", "summary": "Read 1",
                        "lastEvidence": { "claim": "LEAK-SR-EV", "extensions": { "privacy": "private" } }
                    },
                    {
                        "id": "sr-claim", "status": "active",
                        "target": { "kind": "person", "id": "p2" },
                        "statusKind": "trust", "summary": "Read 2",
                        "lastEvidence": { "claim": "Read claim" }
                    },
                    {
                        "id": "sr-empty-ev", "status": "active",
                        "target": { "kind": "person", "id": "p3" },
                        "statusKind": "trust", "summary": "Read 3",
                        "lastEvidence": { "claim": "", "summary": "" }
                    }
                ]
            },
            "candidateActions": {
                "actions": [
                    {
                        "id": "i-full", "status": "active", "actionType": "custom", "customActionType": "intention",
                        "readiness": "ready", "target": { "kind": "self", "id": "eureka" },
                        "summary": "Full intention", "rationale": "Why do this"
                    },
                    {
                        "id": "i-bare", "status": "active", "actionType": "custom", "customActionType": "intention",
                        "readiness": "waiting", "target": {},
                        "summary": "Bare intention"
                    }
                ]
            }
        });
        let rendered = render_seed(&rich, "2026-12-06T00:00:00Z", "r-1");
        for expected in [
            "Voice: clear and dry\n",
            "Jurisdiction: GameCult\n",
            "Home: room:#swarm:gamecult.org (Swarm)\n",
            "Handles: matrix:@eureka:gamecult.org\n",
            "- [st-full] (active, self:eureka): Full thought | claim: Claim A | question: Question A | tension: Tension A | action: Action A\n",
            "- [st-bare] (active): Bare thought\n",
            "- [st-kind-only] (active, room:): Kind-only target\n",
            "- sense [s1] Matrix: Reads rooms (lacks: audio)\n",
            "- actuator [a1] Mouth: Speaks\n",
            "Situational State:\n",
            "- [b-claim] p1 [ally] trust=0.50 tension=0.20: Bond 1 | lastEvidence: Claim only (was: )\n",
            "- [b-sum] p2 [ally] trust=0.50 tension=0.20: Bond 2 | lastEvidence:  (was: Summary only)\n",
            "- [b-empty-ev] p3 [ally] trust=0.50 tension=0.20: Bond 3\n",
            "- [sr-priv-ev] person:p1 [trust, conf=0.50]: Read 1\n",
            "- [sr-claim] person:p2 [trust, conf=0.50]: Read 2 | lastEvidence: Read claim (was: )\n",
            "- [sr-empty-ev] person:p3 [trust, conf=0.50]: Read 3\n",
            "- [i-full] (intention, ready, self:eureka): Full intention | rationale: Why do this\n",
            "- [i-bare] (intention, waiting): Bare intention\n",
        ] {
            assert!(rendered.contains(expected), "missing `{expected}` in:\n{rendered}");
        }
        for absent in [
            "SKIP-NO-SYS",
            "SKIP-NO-HANDLE",
            "LEAK-SR-EV",
            "xyzzy",
            "Stable Dispositions:",
            "Behavioral Dimensions:",
            "Presentation Strategy:",
            "Voice Style:",
            "Underlying Organization:",
        ] {
            assert!(!rendered.contains(absent), "unexpected `{absent}` in:\n{rendered}");
        }

        // Minimal document omits optional headers when absent, and actuators alone still render Embodiment.
        let actuators_only = json!({
            "personaId": "eureka",
            "publicName": "Eureka",
            "presentation": { "homeContext": {} },
            "embodiment": {
                "senses": [],
                "actuators": [{ "id": "a1", "status": "active", "label": "Mouth", "summary": "Speaks" }]
            }
        });
        let min_rendered = render_seed(&actuators_only, "2026-12-06T00:00:00Z", "r-2");
        assert!(min_rendered.contains("Embodiment:\n- actuator [a1] Mouth: Speaks\n"), "{min_rendered}");
        for absent in ["Voice:", "Jurisdiction:", "Home:", "Handles:"] {
            assert!(!min_rendered.contains(absent), "unexpected `{absent}` in:\n{min_rendered}");
        }
    }

    #[test]
    fn render_seed_at_filters_expired_intentions_at_exact_boundary() {
        let now = DateTime::parse_from_rfc3339("2026-12-06T12:00:00Z").unwrap().with_timezone(&Utc);
        let doc = json!({
            "personaId": "eureka",
            "publicName": "Eureka",
            "candidateActions": {
                "actions": [
                    {
                        "id": "i-live", "status": "active", "actionType": "custom", "customActionType": "intention",
                        "readiness": "ready", "target": { "kind": "self", "id": "eureka" },
                        "summary": "KEEP-FUTURE-INTENTION", "expiresAt": "2026-12-06T12:00:01Z"
                    },
                    {
                        "id": "i-eq", "status": "active", "actionType": "custom", "customActionType": "intention",
                        "readiness": "ready", "target": { "kind": "self", "id": "eureka" },
                        "summary": "HIDE-BOUNDARY-INTENTION", "expiresAt": "2026-12-06T12:00:00Z"
                    },
                    {
                        "id": "i-past", "status": "active", "actionType": "custom", "customActionType": "intention",
                        "readiness": "waiting", "target": { "kind": "self", "id": "eureka" },
                        "summary": "HIDE-PAST-INTENTION", "expiresAt": "2026-12-06T11:59:59Z"
                    },
                    {
                        "id": "i-readiness", "status": "active", "actionType": "custom", "customActionType": "intention",
                        "readiness": "expired", "target": { "kind": "self", "id": "eureka" },
                        "summary": "HIDE-EXPIRED-READINESS", "expiresAt": "2026-12-06T13:00:00Z"
                    }
                ]
            }
        });
        let rendered = render_seed_at(&doc, "2026-12-06T12:00:00Z", "r-exp", now);
        assert!(rendered.contains("KEEP-FUTURE-INTENTION"), "{rendered}");
        for hidden in ["HIDE-BOUNDARY-INTENTION", "HIDE-PAST-INTENTION", "HIDE-EXPIRED-READINESS"] {
            assert!(!rendered.contains(hidden), "expired `{hidden}` leaked in:\n{rendered}");
        }
    }

    #[test]
    fn persona_put_trouble_too_large_hint_mentions_memory_and_intention_prune_and_drop() {
        let trouble = persona_put_trouble(ClientError::TooLarge { bytes: 70_000, limit: 65_536 });
        assert_eq!(trouble.exit(), 2);
        let rendered = trouble.to_string();
        for expected in [
            "TooLarge:",
            "huginn persona memory prune",
            "huginn persona memory drop",
            "huginn persona intention prune",
            "huginn persona intention drop",
        ] {
            assert!(rendered.contains(expected), "missing `{expected}` in `{rendered}`");
        }
    }

    #[test]
    fn is_prunable_intention_matches_retired_resolved_or_expired_intentions_only() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z").unwrap().with_timezone(&Utc);
        let retired = json!({ "id": "i1", "status": "retired", "actionType": "custom", "customActionType": "intention", "readiness": "ready" });
        let resolved = json!({ "id": "i2", "status": "resolved", "actionType": "custom", "customActionType": "intention", "readiness": "waiting" });
        let expired = json!({ "id": "i3", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "expired" });
        let ts_expired = json!({ "id": "i8", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "ready", "expiresAt": "2026-12-01T12:00:00Z" });
        let ts_future = json!({ "id": "i9", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "ready", "expiresAt": "2026-12-01T12:00:01Z" });
        let active_ready = json!({ "id": "i4", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "ready" });
        let active_waiting = json!({ "id": "i5", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "waiting" });
        let active_draft = json!({ "id": "i6", "status": "draft", "actionType": "custom", "customActionType": "intention", "readiness": "draft" });
        let active_blocked = json!({ "id": "i7", "status": "active", "actionType": "custom", "customActionType": "intention", "readiness": "blocked" });
        let non_intention_retired = json!({ "id": "a1", "status": "retired", "actionType": "speak", "readiness": "expired" });
        let non_intention_custom = json!({ "id": "a2", "status": "retired", "actionType": "custom", "customActionType": "other", "readiness": "expired" });

        assert!(is_prunable_intention(&retired, now));
        assert!(is_prunable_intention(&resolved, now));
        assert!(is_prunable_intention(&expired, now));
        assert!(is_prunable_intention(&ts_expired, now));
        assert!(!is_prunable_intention(&ts_future, now));
        assert!(!is_prunable_intention(&active_ready, now));
        assert!(!is_prunable_intention(&active_waiting, now));
        assert!(!is_prunable_intention(&active_draft, now));
        assert!(!is_prunable_intention(&active_blocked, now));
        assert!(!is_prunable_intention(&non_intention_retired, now));
        assert!(!is_prunable_intention(&non_intention_custom, now));
    }

    #[test]
    fn memory_prune_clears_retired_memories_and_shields_private_from_cap() {
        let mut state = json!({
            "thoughtMemory": {
                "shortTerm": [
                    { "id": "priv-tag", "status": "active", "tags": ["private"], "updatedAt": "2026-10-01T00:00:00Z" },
                    { "id": "priv-room", "status": "active", "tags": ["room:!dm:gamecult.org"], "updatedAt": "2026-10-02T00:00:00Z" },
                    { "id": "pub-old", "status": "active", "tags": ["public"], "updatedAt": "2026-10-03T00:00:00Z" },
                    { "id": "pub-mid", "status": "active", "tags": ["public"], "updatedAt": "2026-10-04T00:00:00Z" },
                    { "id": "pub-new", "status": "active", "tags": ["public"], "updatedAt": "2026-10-05T00:00:00Z" },
                    { "id": "st-retired", "status": "retired", "tags": ["public"], "updatedAt": "2026-10-06T00:00:00Z" }
                ],
                "memories": [
                    { "id": "mem-keep", "status": "crystallized" },
                    { "id": "mem-retired", "status": "retired" },
                    { "id": "mem-resolved", "status": "resolved" }
                ],
                "incubation": [
                    { "id": "inc-keep", "status": "active" },
                    { "id": "inc-retired", "status": "retired" }
                ]
            }
        });
        let (st, mem, inc) = prune_memories(&mut state, Some(3)).unwrap();
        assert_eq!((st, mem, inc), (3, 2, 1));
        let kept_st: Vec<&str> = state["thoughtMemory"]["shortTerm"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(kept_st, vec!["priv-tag", "priv-room", "pub-new"]);
        let kept_mem: Vec<&str> = state["thoughtMemory"]["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(kept_mem, vec!["mem-keep"]);
        let kept_inc: Vec<&str> = state["thoughtMemory"]["incubation"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(kept_inc, vec!["inc-keep"]);
    }
}
