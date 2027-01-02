//! Active Self session registration (`huginn.self_session.v1`).
//!
//! Stored in the mind's CultCache beside pipeline documents, the persona
//! document, and face notices, keyed by `SelfSession.label`. Persona sessions
//! cannot register or unregister Self sessions, and listing on the persona door
//! returns redacted `SelfSessionSummary` records without `conversation_id`.
//!
//! Single-default invariant: at most one active `SelfSession` per Mind may
//! hold `is_default == true`. Registering a session with `is_default == true`
//! clears `is_default` on any previous active default inside the same
//! compare-and-swap `receipt::commit`.

use chrono::{DateTime, SecondsFormat, Utc};
use cultcache_rs::{CultCacheEnvelope, DatabaseEntry};
use eureka_pipeline::{Label, OrgRepo, Short, Slug};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::admission::refuse_provenance;
use crate::face_notice::validate_room_target;
use crate::mind::{Mind, unavailable};
use crate::receipt::{self, CommitOutcome, PipelineProvenance};
use crate::refusal::MindRefusal;
use crate::store::MindStore;

/// Maximum number of Matrix rooms one registered Self session may claim.
pub const SELF_SESSION_ROOMS_MAX: usize = 32;
/// Maximum number of repositories one registered Self session may claim.
pub const SELF_SESSION_REPOS_MAX: usize = 32;
/// Maximum UTF-8 byte length of a Self session's conversation id.
pub const SELF_SESSION_CONV_ID_MAX: usize = 128;

/// One registered Self session stored in the mind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelfSession {
    pub label: Label,
    pub conversation_id: Short,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rooms: Vec<Short>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<OrgRepo>,
    pub is_default: bool,
    pub active: bool,
    pub updated_at: String,
    pub updated_at_ms: u64,
    pub updated_by_agent: Short,
    pub updated_by_session: Short,
}

/// Redacted projection of an active Self session returned over the persona door.
/// Omits `conversation_id`, `updated_by_agent`, and `updated_by_session`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelfSessionSummary {
    pub label: Label,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rooms: Vec<Short>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<OrgRepo>,
    pub is_default: bool,
    pub updated_at: String,
}

impl From<SelfSession> for SelfSessionSummary {
    fn from(session: SelfSession) -> Self {
        Self {
            label: session.label,
            rooms: session.rooms,
            repos: session.repos,
            is_default: session.is_default,
            updated_at: session.updated_at,
        }
    }
}

/// CultCache envelope payload for one `SelfSession`, keyed by `session.label`.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "huginn.self_session.v1", schema = "HuginnSelfSessionEntry")]
pub struct HuginnSelfSessionEntry {
    #[cultcache(key = 0)]
    pub session: SelfSession,
}

/// How `RegisterSelf` ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RegisterSelfOutcome {
    Registered {
        session: SelfSession,
        cleared_default: Option<Label>,
        receipt_id: String,
    },
    Refused(MindRefusal),
}

/// How `UnregisterSelf` ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum UnregisterSelfOutcome {
    Unregistered { label: Label, receipt_id: String },
    AlreadyInactive { label: Label },
    Refused(MindRefusal),
}

fn invalid(field: &str, value: Option<String>, message: impl Into<String>) -> MindRefusal {
    MindRefusal::SelectionInvalid {
        field: field.into(),
        value,
        message: message.into(),
    }
}

fn decode_session(envelope: &CultCacheEnvelope) -> Result<SelfSession, MindRefusal> {
    rmp_serde::from_slice::<HuginnSelfSessionEntry>(&envelope.payload)
        .map(|entry| entry.session)
        .map_err(|error| MindRefusal::Unavailable {
            detail: format!("stored self session {} does not decode: {error}", envelope.key),
        })
}

/// Validates a Self session conversation id: non-blank, <= 128 bytes, no whitespace or control characters.
pub fn validate_conversation_id(raw: &str) -> Result<(), MindRefusal> {
    let bad = |msg: &str| invalid("conversation_id", None, msg);
    if raw.trim().is_empty() {
        return Err(bad("conversation_id must not be blank"));
    }
    if raw.len() > SELF_SESSION_CONV_ID_MAX {
        return Err(bad("conversation_id exceeds 128 bytes"));
    }
    if raw
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(bad("conversation_id must not contain whitespace or control characters"));
    }
    Ok(())
}

impl<S: MindStore> Mind<S> {
    /// Registers or updates an active Self session, atomically clearing any previous active default when `is_default` is true.
    #[allow(clippy::too_many_arguments)]
    pub fn register_self(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        label: Label,
        conversation_id: Short,
        rooms: Vec<Short>,
        repos: Vec<OrgRepo>,
        is_default: bool,
        now: DateTime<Utc>,
    ) -> RegisterSelfOutcome {
        match self.register_self_steps(instance, provenance, label, conversation_id, rooms, repos, is_default, now) {
            Ok(outcome) => outcome,
            Err(refusal) => RegisterSelfOutcome::Refused(refusal),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn register_self_steps(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        label: Label,
        conversation_id: Short,
        rooms: Vec<Short>,
        repos: Vec<OrgRepo>,
        is_default: bool,
        now: DateTime<Utc>,
    ) -> Result<RegisterSelfOutcome, MindRefusal> {
        let _ = self.image()?;
        self.require_instance(instance)?;
        refuse_provenance(&provenance)?;
        if provenance.imported_from.is_some() {
            return Err(invalid(
                "provenance.imported_from",
                None,
                "register_self cannot carry imported_from",
            ));
        }
        if self.is_empty() {
            return Err(MindRefusal::MissingIdentity);
        }
        label.validate_label().map_err(MindRefusal::Document)?;
        validate_conversation_id(&conversation_id.0)?;

        if rooms.len() > SELF_SESSION_ROOMS_MAX {
            return Err(invalid(
                "rooms",
                Some(rooms.len().to_string()),
                format!("at most {SELF_SESSION_ROOMS_MAX} rooms per self session"),
            ));
        }
        let mut deduped_rooms: Vec<Short> = Vec::with_capacity(rooms.len());
        for room in rooms {
            validate_room_target(&room.0)?;
            if !deduped_rooms.contains(&room) {
                deduped_rooms.push(room);
            }
        }

        if repos.len() > SELF_SESSION_REPOS_MAX {
            return Err(invalid(
                "repos",
                Some(repos.len().to_string()),
                format!("at most {SELF_SESSION_REPOS_MAX} repos per self session"),
            ));
        }
        let mut deduped_repos: Vec<OrgRepo> = Vec::with_capacity(repos.len());
        for repo in repos {
            repo.validate_org_repo().map_err(MindRefusal::Document)?;
            if !deduped_repos.contains(&repo) {
                deduped_repos.push(repo);
            }
        }

        let mut strong_reads: Vec<CultCacheEnvelope> = Vec::new();
        let mut writes: Vec<CultCacheEnvelope> = Vec::new();
        let mut cleared_default: Option<Label> = None;
        let mut other_defaults: Vec<SelfSession> = Vec::new();
        let mut max_read_ms: Option<u64> = None;

        if is_default
            && let Some(keyed) = self.envelopes.get(HuginnSelfSessionEntry::TYPE)
        {
            for envelope in keyed.values() {
                let other = decode_session(envelope)?;
                if other.label != label && other.active && other.is_default {
                    strong_reads.push(envelope.clone());
                    max_read_ms = Some(max_read_ms.map_or(other.updated_at_ms, |m| m.max(other.updated_at_ms)));
                    if cleared_default.is_none() {
                        cleared_default = Some(other.label.clone());
                    }
                    other_defaults.push(other);
                }
            }
        }

        if let Some(existing_env) = self.raw_envelope(HuginnSelfSessionEntry::TYPE, &label.0) {
            let existing = decode_session(existing_env)?;
            max_read_ms = Some(max_read_ms.map_or(existing.updated_at_ms, |m| m.max(existing.updated_at_ms)));
            strong_reads.push(existing_env.clone());
        }

        let updated_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let raw_ms = u64::try_from(now.timestamp_millis()).unwrap_or(0);
        let updated_at_ms = match max_read_ms {
            Some(prev) => raw_ms.max(prev.saturating_add(1)),
            None => raw_ms,
        };

        for mut other in other_defaults {
            other.is_default = false;
            other.updated_at = updated_at.clone();
            other.updated_at_ms = updated_at_ms;
            other.updated_by_agent = provenance.agent.clone();
            other.updated_by_session = provenance.session.clone();
            let (updated, _) = self
                .cache()
                .prepare_entry_named(other.label.0.clone(), &HuginnSelfSessionEntry { session: other })
                .map_err(unavailable)?;
            writes.push(updated);
        }

        let session = SelfSession {
            label: label.clone(),
            conversation_id,
            rooms: deduped_rooms,
            repos: deduped_repos,
            is_default,
            active: true,
            updated_at,
            updated_at_ms,
            updated_by_agent: provenance.agent.clone(),
            updated_by_session: provenance.session.clone(),
        };
        let (envelope, _) = self
            .cache()
            .prepare_entry_named(label.0.clone(), &HuginnSelfSessionEntry { session: session.clone() })
            .map_err(unavailable)?;
        writes.push(envelope);

        let mind = self.instance().clone();
        let candidate = receipt::candidate(&mind, provenance, &strong_reads, &writes, receipt::head(self)? + 1, now)?;
        match receipt::commit(self, candidate, strong_reads, writes)? {
            CommitOutcome::Committed(receipt) => Ok(RegisterSelfOutcome::Registered {
                session,
                cleared_default,
                receipt_id: receipt.receipt_id,
            }),
            CommitOutcome::Conflict(_) => Err(MindRefusal::Unavailable {
                detail: "register_self commit lost compare-and-swap; retry".into(),
            }),
        }
    }

    /// Marks a registered Self session inactive and clears `is_default` atomically.
    pub fn unregister_self(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        label: Label,
        now: DateTime<Utc>,
    ) -> UnregisterSelfOutcome {
        match self.unregister_self_steps(instance, provenance, label, now) {
            Ok(outcome) => outcome,
            Err(refusal) => UnregisterSelfOutcome::Refused(refusal),
        }
    }

    fn unregister_self_steps(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        label: Label,
        now: DateTime<Utc>,
    ) -> Result<UnregisterSelfOutcome, MindRefusal> {
        let _ = self.image()?;
        self.require_instance(instance)?;
        refuse_provenance(&provenance)?;
        if provenance.imported_from.is_some() {
            return Err(invalid(
                "provenance.imported_from",
                None,
                "unregister_self cannot carry imported_from",
            ));
        }
        if self.is_empty() {
            return Err(MindRefusal::MissingIdentity);
        }
        label.validate_label().map_err(MindRefusal::Document)?;

        let Some(envelope) = self.raw_envelope(HuginnSelfSessionEntry::TYPE, &label.0) else {
            return Err(invalid("label", Some(label.0), "unknown self session label"));
        };
        let mut session = decode_session(envelope)?;
        if !session.active {
            return Ok(UnregisterSelfOutcome::AlreadyInactive { label });
        }

        let strong_reads = vec![envelope.clone()];
        let updated_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let raw_ms = u64::try_from(now.timestamp_millis()).unwrap_or(0);
        let updated_at_ms = raw_ms.max(session.updated_at_ms.saturating_add(1));
        session.active = false;
        session.is_default = false;
        session.updated_at = updated_at;
        session.updated_at_ms = updated_at_ms;
        session.updated_by_agent = provenance.agent.clone();
        session.updated_by_session = provenance.session.clone();

        let (updated, _) = self
            .cache()
            .prepare_entry_named(label.0.clone(), &HuginnSelfSessionEntry { session })
            .map_err(unavailable)?;
        let writes = vec![updated];
        let mind = self.instance().clone();
        let candidate = receipt::candidate(&mind, provenance, &strong_reads, &writes, receipt::head(self)? + 1, now)?;
        match receipt::commit(self, candidate, strong_reads, writes)? {
            CommitOutcome::Committed(receipt) => Ok(UnregisterSelfOutcome::Unregistered {
                label,
                receipt_id: receipt.receipt_id,
            }),
            CommitOutcome::Conflict(_) => Err(MindRefusal::Unavailable {
                detail: "unregister_self commit lost compare-and-swap; retry".into(),
            }),
        }
    }

    /// Active registered Self sessions sorted ascending by `label`. Fails closed on any corrupt row.
    pub fn list_self_sessions(&self) -> Result<Vec<SelfSession>, MindRefusal> {
        let _ = self.image()?;
        let Some(keyed) = self.envelopes.get(HuginnSelfSessionEntry::TYPE) else {
            return Ok(Vec::new());
        };
        let mut active = Vec::new();
        for envelope in keyed.values() {
            let session = decode_session(envelope)?;
            if session.active {
                active.push(session);
            }
        }
        active.sort_by(|left, right| left.label.0.cmp(&right.label.0));
        Ok(active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{INSTANCE, OTHER_INSTANCE, now, opened, provenance, seed, slug};
    use crate::receipt::Faculty;
    use crate::store::test_stores::MemoryStore;
    use crate::wire::IndexStatus;
    use chrono::Duration;
    use cultnet_rs::Selection;

    fn seeded_over(store: &MemoryStore) -> Mind<MemoryStore> {
        let mut mind = opened(store.clone(), INSTANCE);
        seed(&mut mind);
        mind
    }

    #[test]
    fn register_single_default_flip_unregister_and_reopen() {
        let root = tempfile::tempdir().unwrap();
        let inst = slug(INSTANCE);
        let t1 = now();
        let t2 = t1 + Duration::seconds(5);
        let t3 = t1 + Duration::seconds(10);
        let t4 = t1 + Duration::seconds(15);

        let docs_before;
        {
            let mut mind = Mind::open(root.path(), &inst).unwrap();
            seed(&mut mind);
            docs_before = mind.status(IndexStatus::Current).documents;

            // Register first default session with duplicate rooms & repos (deduped preserving order).
            let out_a = mind.register_self(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("beta".into()),
                Short("conv-beta-1".into()),
                vec![
                    Short("#swarm:gamecult.org".into()),
                    Short("!dm1:gamecult.org".into()),
                    Short("#swarm:gamecult.org".into()),
                ],
                vec![
                    OrgRepo("GameCult/Huginn".into()),
                    OrgRepo("GameCult/Eureka".into()),
                    OrgRepo("GameCult/Huginn".into()),
                ],
                true,
                t1,
            );
            let RegisterSelfOutcome::Registered { session, cleared_default, .. } = out_a else {
                panic!("expected Registered: {out_a:?}");
            };
            assert!(session.active && session.is_default);
            assert_eq!(cleared_default, None);
            assert_eq!(
                session.rooms,
                vec![Short("#swarm:gamecult.org".into()), Short("!dm1:gamecult.org".into())]
            );
            assert_eq!(
                session.repos,
                vec![OrgRepo("GameCult/Huginn".into()), OrgRepo("GameCult/Eureka".into())]
            );

            // Register second default session: atomically clears `beta`'s default in the same commit.
            let out_b = mind.register_self(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("alpha".into()),
                Short("conv-alpha-1".into()),
                vec![Short("#dev:gamecult.org".into())],
                vec![OrgRepo("GameCult/Huginn".into())],
                true,
                t2,
            );
            let RegisterSelfOutcome::Registered { session: alpha, cleared_default, .. } = out_b else {
                panic!("expected Registered: {out_b:?}");
            };
            assert!(alpha.active && alpha.is_default);
            assert_eq!(cleared_default, Some(Label("beta".into())));

            // Listed ascending by label; exactly one active session is default.
            let active = mind.list_self_sessions().unwrap();
            let labels: Vec<&str> = active.iter().map(|s| s.label.0.as_str()).collect();
            assert_eq!(labels, ["alpha", "beta"]);
            assert!(active[0].is_default);
            assert!(!active[1].is_default);

            // Updating existing label without flipping default keeps other default intact.
            let out_b2 = mind.register_self(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("beta".into()),
                Short("conv-beta-2".into()),
                vec![],
                vec![],
                false,
                t3,
            );
            assert!(matches!(
                out_b2,
                RegisterSelfOutcome::Registered { cleared_default: None, .. }
            ));

            // Unregister alpha -> active=false, is_default=false; second unregister -> AlreadyInactive.
            let unreg = mind.unregister_self(&inst, provenance(Faculty::SelfFaculty), Label("alpha".into()), t4);
            assert!(matches!(unreg, UnregisterSelfOutcome::Unregistered { ref label, .. } if label.0 == "alpha"));
            let unreg_again = mind.unregister_self(&inst, provenance(Faculty::SelfFaculty), Label("alpha".into()), t4);
            assert_eq!(unreg_again, UnregisterSelfOutcome::AlreadyInactive { label: Label("alpha".into()) });

            // SelfSession entries are not counted in MindStatus.documents.
            assert_eq!(mind.status(IndexStatus::Current).documents, docs_before);
            assert!(mind.query(&Selection::default()).unwrap().matched > 0);
        }

        // Reopen from disk: Image::build & AdmissionIndex::build accept multi-write self_session receipts cleanly.
        let reopened = Mind::open(root.path(), &inst).unwrap();
        let active = reopened.list_self_sessions().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].label.0, "beta");
        assert_eq!(active[0].conversation_id.0, "conv-beta-2");
        assert!(!active[0].is_default);
        assert_eq!(reopened.status(IndexStatus::Current).documents, docs_before);
        assert!(reopened.query(&Selection::default()).unwrap().matched > 0);
    }

    #[test]
    fn register_and_unregister_validation_and_fail_closed() {
        let store = MemoryStore::new();
        let mut mind = seeded_over(&store);
        let inst = slug(INSTANCE);

        // Bad conversation_id values.
        for bad in ["", "   ", "has space", "has\nnewline", "has\x00nul", &"a".repeat(SELF_SESSION_CONV_ID_MAX + 1)] {
            let out = mind.register_self(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("s1".into()),
                Short(bad.into()),
                vec![],
                vec![],
                false,
                now(),
            );
            assert!(
                matches!(out, RegisterSelfOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "conversation_id"),
                "expected refusal for {bad:?}, got {out:?}"
            );
        }

        // Bad room and repo values.
        let bad_room = mind.register_self(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("s1".into()),
            Short("conv-1".into()),
            vec![Short("not-a-room".into())],
            vec![],
            false,
            now(),
        );
        assert!(matches!(
            bad_room,
            RegisterSelfOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "room"
        ));

        let bad_repo = mind.register_self(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("s1".into()),
            Short("conv-1".into()),
            vec![],
            vec![OrgRepo("not-an-org-repo".into())],
            false,
            now(),
        );
        assert!(matches!(bad_repo, RegisterSelfOutcome::Refused(MindRefusal::Document(_))));

        // Too many rooms / repos.
        let many_rooms: Vec<Short> = (0..=SELF_SESSION_ROOMS_MAX).map(|i| Short(format!("#r{i}:gamecult.org"))).collect();
        let out_rooms = mind.register_self(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("s1".into()),
            Short("conv-1".into()),
            many_rooms,
            vec![],
            false,
            now(),
        );
        assert!(matches!(
            out_rooms,
            RegisterSelfOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "rooms"
        ));

        let many_repos: Vec<OrgRepo> = (0..=SELF_SESSION_REPOS_MAX).map(|i| OrgRepo(format!("GameCult/R{i}"))).collect();
        let out_repos = mind.register_self(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("s1".into()),
            Short("conv-1".into()),
            vec![],
            many_repos,
            false,
            now(),
        );
        assert!(matches!(
            out_repos,
            RegisterSelfOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "repos"
        ));

        // Foreign instance refused.
        let foreign = mind.register_self(
            &slug(OTHER_INSTANCE),
            provenance(Faculty::SelfFaculty),
            Label("s1".into()),
            Short("conv-1".into()),
            vec![],
            vec![],
            false,
            now(),
        );
        assert!(matches!(foreign, RegisterSelfOutcome::Refused(MindRefusal::ForeignInstance { .. })));

        // Unregister unknown label refused SelectionInvalid.
        let unknown = mind.unregister_self(&inst, provenance(Faculty::SelfFaculty), Label("missing".into()), now());
        assert!(matches!(
            unknown,
            UnregisterSelfOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "label"
        ));

        // Corrupt row fails closed.
        let ok = mind.register_self(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("s1".into()),
            Short("conv-1".into()),
            vec![],
            vec![],
            false,
            now(),
        );
        assert!(matches!(ok, RegisterSelfOutcome::Registered { .. }));
        let env = mind
            .envelopes
            .get_mut(HuginnSelfSessionEntry::TYPE)
            .unwrap()
            .get_mut("s1")
            .unwrap();
        env.payload = vec![0xc1];
        assert!(matches!(mind.list_self_sessions(), Err(MindRefusal::Unavailable { .. })));
    }
}
