//! Self -> Face announcements and escalation replies (`huginn.face_notice.v1`).
//!
//! Stored in the mind's CultCache beside pipeline documents and the persona
//! document, keyed by `FaceNotice.id`. Self queues notices on the full door
//! (`NotifyFace`); Face polls pending notices (`PendingFaceNotices`) and
//! acknowledges them (`AckFaceNotices`) over the persona door.
//!
//! Each notice resolves to either a Matrix destination (room alias or DM room
//! id) or `FaceNoticeTarget::Internal` for a private, roomless Self -> Face
//! note. When `answers` cites escalated `FollowUp` records, target resolution
//! binds the notice to those follow-ups' stored `MemoryOrigin` so a reply to
//! a DM escalation cannot accidentally leak into a public room.

use std::collections::BTreeSet;

use chrono::{DateTime, SecondsFormat, Utc};
use cultcache_rs::{CultCacheEnvelope, DatabaseEntry};
use eureka_pipeline::{Label, MemoryOrigin, Para, PipelineDocument, PipelineKind, PipelineRef, Short, Slug};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::admission::refuse_provenance;
use crate::mind::{Mind, unavailable};
use crate::receipt::{self, CommitOutcome, PipelineProvenance};
use crate::refusal::MindRefusal;
use crate::store::MindStore;

/// Maximum UTF-8 byte length of a face notice's text body.
pub const FACE_NOTICE_TEXT_MAX: usize = 4000;
/// Maximum number of answered `FollowUp` references one notice may cite.
pub const FACE_NOTICE_ANSWERS_MAX: usize = 16;
/// Maximum number of pending notices returned or acknowledged in one batch.
pub const FACE_NOTICE_BATCH_MAX: usize = 64;

const ROOM_TARGET_MAX: usize = 200;

/// Lifecycle state of one Self -> Face notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum FaceNoticeStatus {
    Pending,
    Acked,
}

/// Destination for a Self -> Face notice (a Matrix room/DM or a private internal note).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum FaceNoticeTarget {
    Room {
        room: Short,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        heard_from: Vec<Short>,
    },
    Direct {
        room: Short,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        with: Vec<Short>,
    },
    Internal,
}

impl FaceNoticeTarget {
    /// The Matrix room alias (`#...`) or room id (`!...`) to speak in, if any.
    pub fn room(&self) -> Option<&str> {
        match self {
            Self::Room { room, .. } | Self::Direct { room, .. } => Some(room.0.as_str()),
            Self::Internal => None,
        }
    }
}

/// One Self -> Face handoff stored in the mind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FaceNotice {
    pub id: Label,
    pub target: FaceNoticeTarget,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<PipelineRef>,
    pub text: Para,
    pub status: FaceNoticeStatus,
    pub created_at: String,
    pub created_at_ms: u64,
    pub sender_agent: Short,
    pub sender_session: Short,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<String>,
}

/// CultCache envelope payload for one `FaceNotice`, keyed by `notice.id`.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "huginn.face_notice.v1", schema = "HuginnFaceNoticeEntry")]
pub struct HuginnFaceNoticeEntry {
    #[cultcache(key = 0)]
    pub notice: FaceNotice,
}

/// How `NotifyFace` ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum NotifyFaceOutcome {
    Queued { id: Label, target: FaceNoticeTarget, receipt_id: String },
    AlreadyQueued { id: Label, target: FaceNoticeTarget, status: FaceNoticeStatus },
    Refused(MindRefusal),
}

/// How `AckFaceNotices` ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum AckFaceNoticesOutcome {
    Acked { acked: u32, already_acked: u32, receipt_id: Option<String> },
    Refused(MindRefusal),
}

fn invalid(field: &str, value: Option<String>, message: impl Into<String>) -> MindRefusal {
    MindRefusal::SelectionInvalid {
        field: field.into(),
        value,
        message: message.into(),
    }
}

fn decode_notice(envelope: &CultCacheEnvelope) -> Result<FaceNotice, MindRefusal> {
    rmp_serde::from_slice::<HuginnFaceNoticeEntry>(&envelope.payload)
        .map(|entry| entry.notice)
        .map_err(|error| MindRefusal::Unavailable {
            detail: format!("stored face notice {} does not decode: {error}", envelope.key),
        })
}

/// Validates an explicit Matrix room target (`#alias:server` or `!id:server`).
pub fn validate_room_target(raw: &str) -> Result<FaceNoticeTarget, MindRefusal> {
    let bad = |msg: &str| invalid("room", None, msg);
    if raw.trim().is_empty() {
        return Err(bad("room target must not be blank"));
    }
    if raw.len() > ROOM_TARGET_MAX {
        return Err(bad("room target exceeds 200 bytes"));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
        return Err(bad("room target must not contain whitespace or control characters"));
    }
    if raw.len() < 4 {
        return Err(bad("room target must be a Matrix room alias (#local:server) or room id (!local:server)"));
    }
    let first = raw.as_bytes()[0];
    if first != b'#' && first != b'!' {
        return Err(bad("room target must start with '#' or '!'"));
    }
    let Some((local, server)) = raw[1..].split_once(':') else {
        return Err(bad("room target must contain ':' separating localpart and server"));
    };
    if local.is_empty() || server.is_empty() {
        return Err(bad("room target must have non-empty localpart and server"));
    }
    if first == b'#' {
        Ok(FaceNoticeTarget::Room { room: Short(raw.to_string()), heard_from: Vec::new() })
    } else {
        Ok(FaceNoticeTarget::Direct { room: Short(raw.to_string()), with: Vec::new() })
    }
}

fn push_unique_shorts(dest: &mut Vec<Short>, incoming: &[Short]) {
    for item in incoming {
        if !dest.contains(item) {
            dest.push(item.clone());
        }
    }
}

fn dedupe_shorts(items: &[Short]) -> Vec<Short> {
    let mut out = Vec::with_capacity(items.len());
    push_unique_shorts(&mut out, items);
    out
}

/// Resolves the Matrix target and strong-read envelopes for a notice.
pub fn resolve_target<S: MindStore>(
    mind: &Mind<S>,
    explicit_room: Option<&Short>,
    answers: &[PipelineRef],
) -> Result<(FaceNoticeTarget, Vec<CultCacheEnvelope>), MindRefusal> {
    if answers.len() > FACE_NOTICE_ANSWERS_MAX {
        return Err(invalid(
            "answers",
            Some(answers.len().to_string()),
            format!("at most {FACE_NOTICE_ANSWERS_MAX} answered follow-ups per notice"),
        ));
    }

    let mut seen: BTreeSet<(PipelineKind, &str)> = BTreeSet::new();
    let mut strong_reads: Vec<CultCacheEnvelope> = Vec::with_capacity(answers.len());
    let mut resolved: Option<FaceNoticeTarget> = None;

    for ans in answers {
        if ans.kind != PipelineKind::FollowUp {
            return Err(invalid("answers", None, "answers may only reference FollowUp documents"));
        }
        ans.validate_ref().map_err(MindRefusal::Document)?;
        if !seen.insert((ans.kind, ans.id.0.as_str())) {
            return Err(invalid("answers", None, "duplicate follow-up in answers"));
        }
        let Some(envelope) = mind.raw_envelope(PipelineKind::FollowUp.type_id(), &ans.id.0) else {
            return Err(MindRefusal::MissingReference {
                kind: PipelineKind::FollowUp,
                id: ans.id.0.clone(),
            });
        };
        let document = PipelineDocument::decode(envelope).map_err(|refusal| MindRefusal::Unavailable {
            detail: format!("stored follow-up {} does not decode: {refusal}", ans.id.0),
        })?;
        let PipelineDocument::FollowUp(follow_up) = document else {
            return Err(MindRefusal::Unavailable {
                detail: format!("stored document {} is not a FollowUp", ans.id.0),
            });
        };
        strong_reads.push(envelope.clone());

        let candidate = match &follow_up.origin {
            Some(MemoryOrigin::Direct { room, with }) => {
                if room.0.trim().is_empty() {
                    return Err(invalid(
                        "answers",
                        None,
                        "follow-up direct origin has no valid room target",
                    ));
                }
                validate_room_target(&room.0).map_err(|err| match err {
                    MindRefusal::SelectionInvalid { message, .. } => invalid("answers", None, message),
                    other => other,
                })?;
                if let Some(explicit) = explicit_room
                    && explicit.0 != room.0
                {
                    return Err(invalid("room", None, "explicit --room disagrees with follow-up origin"));
                }
                Some(FaceNoticeTarget::Direct {
                    room: room.clone(),
                    with: dedupe_shorts(with),
                })
            }
            Some(MemoryOrigin::Room { rooms, heard_from }) => {
                let mut listed: Vec<&str> = Vec::new();
                for part in rooms.0.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if !listed.contains(&part) {
                        listed.push(part);
                    }
                }
                if listed.is_empty() {
                    return Err(invalid(
                        "answers",
                        None,
                        "follow-up room origin has no valid room target",
                    ));
                }
                for &part in &listed {
                    validate_room_target(part).map_err(|err| match err {
                        MindRefusal::SelectionInvalid { message, .. } => {
                            invalid("answers", None, message)
                        }
                        other => other,
                    })?;
                }
                match listed.len() {
                    0 => unreachable!("checked above"),
                    1 => {
                        let only = listed[0];
                        if let Some(explicit) = explicit_room
                            && explicit.0 != only
                        {
                            return Err(invalid("room", None, "explicit --room disagrees with follow-up origin"));
                        }
                        Some(FaceNoticeTarget::Room {
                            room: Short(only.to_string()),
                            heard_from: dedupe_shorts(heard_from),
                        })
                    }
                    _ => {
                        let Some(explicit) = explicit_room else {
                            return Err(invalid(
                                "answers",
                                None,
                                "follow-up origin spans multiple rooms; pass --room to choose one of them",
                            ));
                        };
                        if !listed.contains(&explicit.0.as_str()) {
                            return Err(invalid("room", None, "explicit --room disagrees with follow-up origin"));
                        }
                        Some(FaceNoticeTarget::Room {
                            room: explicit.clone(),
                            heard_from: dedupe_shorts(heard_from),
                        })
                    }
                }
            }
            None
            | Some(
                MemoryOrigin::Wake
                | MemoryOrigin::SelfRun { .. }
                | MemoryOrigin::Sleep { .. },
            ) => None,
        };

        if let Some(candidate) = candidate {
            match (&mut resolved, candidate) {
                (None, next) => resolved = Some(next),
                (
                    Some(FaceNoticeTarget::Room { room: cur_room, heard_from: cur_hf }),
                    FaceNoticeTarget::Room { room: new_room, heard_from: new_hf },
                ) if cur_room.0 == new_room.0 => {
                    push_unique_shorts(cur_hf, &new_hf);
                }
                (
                    Some(FaceNoticeTarget::Direct { room: cur_room, with: cur_w }),
                    FaceNoticeTarget::Direct { room: new_room, with: new_w },
                ) if cur_room.0 == new_room.0 => {
                    push_unique_shorts(cur_w, &new_w);
                }
                _ => {
                    return Err(invalid(
                        "answers",
                        None,
                        "answered follow-ups have conflicting conversation origins; notify each conversation separately",
                    ));
                }
            }
        }
    }

    if let Some(target) = resolved {
        return Ok((target, strong_reads));
    }

    match explicit_room {
        Some(explicit) => Ok((validate_room_target(&explicit.0)?, strong_reads)),
        None => Ok((FaceNoticeTarget::Internal, strong_reads)),
    }
}

impl<S: MindStore> Mind<S> {
    /// Queues a Self -> Face notice, or returns `AlreadyQueued` for an identical replay.
    #[allow(clippy::too_many_arguments)]
    pub fn notify_face(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        id: Label,
        room: Option<Short>,
        answers: Vec<PipelineRef>,
        text: Para,
        now: DateTime<Utc>,
    ) -> NotifyFaceOutcome {
        match self.notify_face_steps(instance, provenance, id, room, answers, text, now) {
            Ok(outcome) => outcome,
            Err(refusal) => NotifyFaceOutcome::Refused(refusal),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn notify_face_steps(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        id: Label,
        room: Option<Short>,
        answers: Vec<PipelineRef>,
        text: Para,
        now: DateTime<Utc>,
    ) -> Result<NotifyFaceOutcome, MindRefusal> {
        self.require_instance(instance)?;
        let _ = self.image()?;
        refuse_provenance(&provenance)?;
        if provenance.imported_from.is_some() {
            return Err(invalid(
                "provenance.imported_from",
                None,
                "a face notice cannot carry imported_from",
            ));
        }
        if self.is_empty() {
            return Err(MindRefusal::MissingIdentity);
        }
        id.validate_label().map_err(MindRefusal::Document)?;
        if text.0.trim().is_empty() {
            return Err(invalid("text", None, "notice text must not be blank"));
        }
        if text.0.len() > FACE_NOTICE_TEXT_MAX {
            return Err(invalid(
                "text",
                Some(text.0.len().to_string()),
                format!("notice text exceeds {FACE_NOTICE_TEXT_MAX} bytes"),
            ));
        }

        let (target, strong_reads) = resolve_target(self, room.as_ref(), &answers)?;

        if let Some(existing_env) = self.raw_envelope(HuginnFaceNoticeEntry::TYPE, &id.0) {
            let existing = decode_notice(existing_env)?;
            if existing.target == target && existing.answers == answers && existing.text == text {
                return Ok(NotifyFaceOutcome::AlreadyQueued {
                    id,
                    target: existing.target,
                    status: existing.status,
                });
            }
            return Err(invalid(
                "id",
                Some(id.0),
                "face notice id already exists with different content",
            ));
        }

        let mut max_existing_ms: Option<u64> = None;
        if let Some(keyed) = self.envelopes.get(HuginnFaceNoticeEntry::TYPE) {
            for envelope in keyed.values() {
                let existing = decode_notice(envelope)?;
                max_existing_ms = Some(max_existing_ms.map_or(existing.created_at_ms, |m| m.max(existing.created_at_ms)));
            }
        }

        let created_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let raw_ms = u64::try_from(now.timestamp_millis()).unwrap_or(0);
        let created_at_ms = match max_existing_ms {
            Some(prev) => raw_ms.max(prev.saturating_add(1)),
            None => raw_ms,
        };
        let notice = FaceNotice {
            id: id.clone(),
            target: target.clone(),
            answers,
            text,
            status: FaceNoticeStatus::Pending,
            created_at,
            created_at_ms,
            sender_agent: provenance.agent.clone(),
            sender_session: provenance.session.clone(),
            acked_at: None,
        };
        let mind = self.instance().clone();
        let (envelope, _) = self
            .cache()
            .prepare_entry_named(id.0.clone(), &HuginnFaceNoticeEntry { notice })
            .map_err(unavailable)?;
        let writes = vec![envelope];
        let candidate = receipt::candidate(&mind, provenance, &strong_reads, &writes, receipt::head(self)? + 1, now)?;
        match receipt::commit(self, candidate, strong_reads, writes)? {
            CommitOutcome::Committed(receipt) => Ok(NotifyFaceOutcome::Queued {
                id,
                target,
                receipt_id: receipt.receipt_id,
            }),
            CommitOutcome::Conflict(_) => Err(MindRefusal::Unavailable {
                detail: "face notice commit lost compare-and-swap; retry".into(),
            }),
        }
    }

    /// Pending Self -> Face notices ordered oldest-first by `(created_at_ms, id)`, capped at `FACE_NOTICE_BATCH_MAX`.
    pub fn pending_face_notices(&self) -> Result<Vec<FaceNotice>, MindRefusal> {
        let _ = self.image()?;
        let Some(keyed) = self.envelopes.get(HuginnFaceNoticeEntry::TYPE) else {
            return Ok(Vec::new());
        };
        let mut pending = Vec::new();
        for envelope in keyed.values() {
            let notice = decode_notice(envelope)?;
            if notice.status == FaceNoticeStatus::Pending {
                pending.push(notice);
            }
        }
        pending.sort_by(|left, right| {
            (left.created_at_ms, left.id.0.as_str()).cmp(&(right.created_at_ms, right.id.0.as_str()))
        });
        pending.truncate(FACE_NOTICE_BATCH_MAX);
        Ok(pending)
    }

    /// Marks one or more notices acknowledged in a single atomic commit.
    pub fn ack_face_notices(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        ids: Vec<Label>,
        now: DateTime<Utc>,
    ) -> AckFaceNoticesOutcome {
        match self.ack_face_notices_steps(instance, provenance, ids, now) {
            Ok(outcome) => outcome,
            Err(refusal) => AckFaceNoticesOutcome::Refused(refusal),
        }
    }

    fn ack_face_notices_steps(
        &mut self,
        instance: &Slug,
        provenance: PipelineProvenance,
        ids: Vec<Label>,
        now: DateTime<Utc>,
    ) -> Result<AckFaceNoticesOutcome, MindRefusal> {
        self.require_instance(instance)?;
        let _ = self.image()?;
        refuse_provenance(&provenance)?;
        if provenance.imported_from.is_some() {
            return Err(invalid(
                "provenance.imported_from",
                None,
                "ack_face_notices cannot carry imported_from",
            ));
        }
        if self.is_empty() {
            return Err(MindRefusal::MissingIdentity);
        }
        if ids.is_empty() || ids.len() > FACE_NOTICE_BATCH_MAX {
            return Err(invalid(
                "ids",
                Some(ids.len().to_string()),
                format!("ack_face_notices takes 1 to {FACE_NOTICE_BATCH_MAX} notice ids"),
            ));
        }

        let mut unique: Vec<Label> = Vec::with_capacity(ids.len());
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for id in ids {
            id.validate_label().map_err(MindRefusal::Document)?;
            if seen.insert(id.0.clone()) {
                unique.push(id);
            }
        }

        let acked_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut strong_reads: Vec<CultCacheEnvelope> = Vec::new();
        let mut writes: Vec<CultCacheEnvelope> = Vec::new();
        let mut acked: u32 = 0;
        let mut already_acked: u32 = 0;

        for id in unique {
            let Some(envelope) = self.raw_envelope(HuginnFaceNoticeEntry::TYPE, &id.0) else {
                return Err(invalid("ids", Some(id.0), "unknown face notice id"));
            };
            let mut notice = decode_notice(envelope)?;
            match notice.status {
                FaceNoticeStatus::Acked => {
                    already_acked += 1;
                }
                FaceNoticeStatus::Pending => {
                    strong_reads.push(envelope.clone());
                    notice.status = FaceNoticeStatus::Acked;
                    notice.acked_at = Some(acked_at.clone());
                    let (updated, _) = self
                        .cache()
                        .prepare_entry_named(id.0.clone(), &HuginnFaceNoticeEntry { notice })
                        .map_err(unavailable)?;
                    writes.push(updated);
                    acked += 1;
                }
            }
        }

        if writes.is_empty() {
            return Ok(AckFaceNoticesOutcome::Acked {
                acked: 0,
                already_acked,
                receipt_id: None,
            });
        }

        let mind = self.instance().clone();
        let candidate = receipt::candidate(&mind, provenance, &strong_reads, &writes, receipt::head(self)? + 1, now)?;
        match receipt::commit(self, candidate, strong_reads, writes)? {
            CommitOutcome::Committed(receipt) => Ok(AckFaceNoticesOutcome::Acked {
                acked,
                already_acked,
                receipt_id: Some(receipt.receipt_id),
            }),
            CommitOutcome::Conflict(_) => Err(MindRefusal::Unavailable {
                detail: "ack_face_notices lost compare-and-swap; retry".into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{
        CAMPAIGN, INSTANCE, OTHER_INSTANCE, admit, follow_up, now, opened, provenance, r,
        resolution, seed, slug,
    };
    use crate::receipt::Faculty;
    use crate::store::test_stores::MemoryStore;
    use chrono::Duration;
    use cultnet_rs::Selection;
    use eureka_pipeline::ResolutionOutcome;

    fn seeded_over(store: &MemoryStore) -> Mind<MemoryStore> {
        let mut mind = opened(store.clone(), INSTANCE);
        seed(&mut mind);
        mind
    }

    fn admit_fu(mind: &mut Mind<MemoryStore>, label: &str, origin: Option<MemoryOrigin>) -> PipelineRef {
        let source = r(PipelineKind::Campaign, &format!("{CAMPAIGN}:campaign:self"));
        let PipelineDocument::FollowUp(mut fu) = follow_up(label, source) else { unreachable!() };
        fu.origin = origin;
        let outcome = admit(mind, vec![PipelineDocument::FollowUp(fu)]);
        assert!(matches!(outcome, crate::admission::PipelineAdmissionOutcome::Committed { .. }), "{outcome:?}");
        r(PipelineKind::FollowUp, &format!("{CAMPAIGN}:follow_up:{label}"))
    }

    #[test]
    fn validate_room_target_enforces_matrix_room_grammar() {
        assert_eq!(
            validate_room_target("#swarm:gamecult.org").unwrap(),
            FaceNoticeTarget::Room {
                room: Short("#swarm:gamecult.org".into()),
                heard_from: vec![],
            }
        );
        assert_eq!(
            validate_room_target("!dm123:gamecult.org").unwrap(),
            FaceNoticeTarget::Direct {
                room: Short("!dm123:gamecult.org".into()),
                with: vec![],
            }
        );
        for bad in [
            "",
            "   ",
            "swarm:gamecult.org",
            "@user:gamecult.org",
            "#no-server",
            "#:gamecult.org",
            "#room:",
            "!:a",
            "#a b:gamecult.org",
            "#a\nb:gamecult.org",
            "#a\x00b:gamecult.org",
            &format!("#{}:gamecult.org", "a".repeat(200)),
        ] {
            assert!(
                matches!(validate_room_target(bad), Err(MindRefusal::SelectionInvalid { ref field, .. }) if field == "room"),
                "expected refusal for {bad:?}"
            );
        }
    }

    #[test]
    fn notify_face_proactive_replay_conflict_and_ack_survive_reopen() {
        let root = tempfile::tempdir().unwrap();
        let inst = slug(INSTANCE);
        let t1 = now();
        let t2 = t1 + Duration::seconds(5);
        let t3 = t1 + Duration::seconds(10);
        {
            let mut mind = Mind::open(root.path(), &inst).unwrap();
            seed(&mut mind);

            let out = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-1".into()),
                Some(Short("#swarm:gamecult.org".into())),
                vec![],
                Para("Shipped the fix.".into()),
                t1,
            );
            assert!(matches!(out, NotifyFaceOutcome::Queued { .. }), "{out:?}");

            // Exact replay is idempotent.
            let replay = mind.notify_face(
                &inst,
                provenance(Faculty::Hands),
                Label("fn-1".into()),
                Some(Short("#swarm:gamecult.org".into())),
                vec![],
                Para("Shipped the fix.".into()),
                t2,
            );
            assert_eq!(
                replay,
                NotifyFaceOutcome::AlreadyQueued {
                    id: Label("fn-1".into()),
                    target: FaceNoticeTarget::Room {
                        room: Short("#swarm:gamecult.org".into()),
                        heard_from: vec![],
                    },
                    status: FaceNoticeStatus::Pending,
                }
            );

            // Different content under the same id is refused.
            let conflict = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-1".into()),
                Some(Short("#swarm:gamecult.org".into())),
                vec![],
                Para("Changed text.".into()),
                t2,
            );
            assert!(matches!(
                conflict,
                NotifyFaceOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "id"
            ));

            // Second notice admitted with an earlier wall-clock timestamp is clamped
            // monotonically after fn-1 so clock rollback cannot reorder delivery.
            let earlier = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-2".into()),
                Some(Short("!dm:gamecult.org".into())),
                vec![],
                Para("Earlier.".into()),
                t1 - Duration::seconds(2),
            );
            assert!(matches!(earlier, NotifyFaceOutcome::Queued { .. }));

            let pending = mind.pending_face_notices().unwrap();
            let ids: Vec<&str> = pending.iter().map(|n| n.id.0.as_str()).collect();
            assert_eq!(ids, ["fn-1", "fn-2"]);
            assert!(pending[1].created_at_ms > pending[0].created_at_ms);

            // Ack fn-1 once; second ack reports already_acked with receipt_id None.
            let ack = mind.ack_face_notices(
                &inst,
                provenance(Faculty::Member),
                vec![Label("fn-1".into()), Label("fn-1".into())],
                t3,
            );
            assert!(matches!(
                ack,
                AckFaceNoticesOutcome::Acked { acked: 1, already_acked: 0, receipt_id: Some(_) }
            ));

            let ack_again = mind.ack_face_notices(
                &inst,
                provenance(Faculty::Member),
                vec![Label("fn-1".into())],
                t3 + Duration::seconds(1),
            );
            assert_eq!(
                ack_again,
                AckFaceNoticesOutcome::Acked { acked: 0, already_acked: 1, receipt_id: None }
            );

            // Replay after ack reports Acked status.
            let replay_acked = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-1".into()),
                Some(Short("#swarm:gamecult.org".into())),
                vec![],
                Para("Shipped the fix.".into()),
                t3 + Duration::seconds(2),
            );
            assert!(matches!(
                replay_acked,
                NotifyFaceOutcome::AlreadyQueued { status: FaceNoticeStatus::Acked, .. }
            ));

            // Pipeline queries and reads still work cleanly after double-written notice key.
            assert!(mind.query(&Selection::default()).unwrap().matched > 0);
        }

        // Reopen from disk: Image::build & AdmissionIndex::build accept the acked notice receipt cleanly.
        let reopened = Mind::open(root.path(), &inst).unwrap();
        let pending = reopened.pending_face_notices().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id.0, "fn-2");
        assert!(reopened.query(&Selection::default()).unwrap().matched > 0);
    }

    #[test]
    fn resolve_target_binds_dm_and_room_origins_and_blocks_leaks() {
        let store = MemoryStore::new();
        let mut mind = seeded_over(&store);
        let inst = slug(INSTANCE);

        let dm_fu = admit_fu(
            &mut mind,
            "dm-1",
            Some(MemoryOrigin::Direct {
                room: Short("!dm-secret:gamecult.org".into()),
                with: vec![Short("@alice:gamecult.org".into())],
            }),
        );
        let room_fu_a = admit_fu(
            &mut mind,
            "room-a",
            Some(MemoryOrigin::Room {
                rooms: Short("#swarm:gamecult.org".into()),
                heard_from: vec![Short("@bob:gamecult.org".into())],
            }),
        );
        let room_fu_b = admit_fu(
            &mut mind,
            "room-b",
            Some(MemoryOrigin::Room {
                rooms: Short("#swarm:gamecult.org".into()),
                heard_from: vec![Short("@carol:gamecult.org".into()), Short("@bob:gamecult.org".into())],
            }),
        );
        let multi_room_fu = admit_fu(
            &mut mind,
            "multi",
            Some(MemoryOrigin::Room {
                rooms: Short("#swarm:gamecult.org, #dev:gamecult.org".into()),
                heard_from: vec![Short("@dave:gamecult.org".into())],
            }),
        );
        let wake_fu = admit_fu(&mut mind, "wake-1", Some(MemoryOrigin::Wake));
        // Resolve dm_fu to verify resolved follow-ups are still accepted in answers.
        let closed = admit(
            &mut mind,
            vec![resolution(
                dm_fu.clone(),
                ResolutionOutcome::Recorded { reason: "done".into() },
            )],
        );
        assert!(matches!(closed, crate::admission::PipelineAdmissionOutcome::Committed { .. }), "{closed:?}");

        // Answering resolved DM follow-up without --room resolves to Direct target.
        let out = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-dm".into()),
            None,
            vec![dm_fu.clone()],
            Para("Private update.".into()),
            now(),
        );
        assert!(matches!(
            out,
            NotifyFaceOutcome::Queued {
                target: FaceNoticeTarget::Direct { ref room, ref with },
                ..
            } if room.0 == "!dm-secret:gamecult.org" && with == &[Short("@alice:gamecult.org".into())]
        ));

        // Explicit --room disagreeing with DM origin is refused (prevents DM leaks).
        let leak = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-leak".into()),
            Some(Short("#swarm:gamecult.org".into())),
            vec![dm_fu.clone()],
            Para("Should not leak.".into()),
            now(),
        );
        assert!(matches!(
            leak,
            NotifyFaceOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "room"
        ));

        // Two room follow-ups in the same room merge heard_from in order without duplicates.
        let merged = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-merged".into()),
            None,
            vec![room_fu_a.clone(), room_fu_b.clone()],
            Para("Merged.".into()),
            now(),
        );
        assert!(matches!(
            merged,
            NotifyFaceOutcome::Queued {
                target: FaceNoticeTarget::Room { ref room, ref heard_from },
                ..
            } if room.0 == "#swarm:gamecult.org"
                && heard_from == &[Short("@bob:gamecult.org".into()), Short("@carol:gamecult.org".into())]
        ));

        // Conflicting origins (DM + Room) refused.
        let conflict = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-conflict".into()),
            None,
            vec![dm_fu, room_fu_a],
            Para("Mixed.".into()),
            now(),
        );
        assert!(matches!(
            conflict,
            NotifyFaceOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "answers"
        ));

        // Multi-room follow-up without --room is refused; with matching --room it narrows.
        let ambiguous = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-ambig".into()),
            None,
            vec![multi_room_fu.clone()],
            Para("Which room?".into()),
            now(),
        );
        assert!(matches!(
            ambiguous,
            NotifyFaceOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "answers"
        ));
        let narrowed = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-narrow".into()),
            Some(Short("#dev:gamecult.org".into())),
            vec![multi_room_fu],
            Para("Dev room.".into()),
            now(),
        );
        assert!(matches!(
            narrowed,
            NotifyFaceOutcome::Queued {
                target: FaceNoticeTarget::Room { ref room, ref heard_from },
                ..
            } if room.0 == "#dev:gamecult.org" && heard_from == &[Short("@dave:gamecult.org".into())]
        ));

        // Follow-up without conversation origin and no explicit --room resolves to Internal.
        let no_room = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-wake-no-room".into()),
            None,
            vec![wake_fu.clone()],
            Para("Internal note.".into()),
            now(),
        );
        assert!(
            matches!(no_room, NotifyFaceOutcome::Queued { target: FaceNoticeTarget::Internal, .. }),
            "{no_room:?}"
        );
        let with_room = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-wake-ok".into()),
            Some(Short("#swarm:gamecult.org".into())),
            vec![wake_fu],
            Para("Explicit room.".into()),
            now(),
        );
        assert!(
            matches!(with_room, NotifyFaceOutcome::Queued { target: FaceNoticeTarget::Room { .. }, .. }),
            "{with_room:?}"
        );

        // Foreign instance and missing reference checks.
        let foreign = mind.notify_face(
            &slug(OTHER_INSTANCE),
            provenance(Faculty::SelfFaculty),
            Label("fn-foreign".into()),
            Some(Short("#swarm:gamecult.org".into())),
            vec![],
            Para("Hi.".into()),
            now(),
        );
        assert!(matches!(foreign, NotifyFaceOutcome::Refused(MindRefusal::ForeignInstance { .. })));

        let missing = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-missing".into()),
            Some(Short("#swarm:gamecult.org".into())),
            vec![r(PipelineKind::FollowUp, &format!("{CAMPAIGN}:follow_up:does-not-exist"))],
            Para("Hi.".into()),
            now(),
        );
        assert!(matches!(
            missing,
            NotifyFaceOutcome::Refused(MindRefusal::MissingReference { kind: PipelineKind::FollowUp, .. })
        ));
    }

    #[test]
    fn notify_face_internal_replay_conflict_ack_and_reopen() {
        let root = tempfile::tempdir().unwrap();
        let inst = slug(INSTANCE);
        let t1 = now();
        let t2 = t1 + Duration::seconds(5);
        let t3 = t1 + Duration::seconds(10);
        {
            let mut mind = Mind::open(root.path(), &inst).unwrap();
            seed(&mut mind);

            let out = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-int-1".into()),
                None,
                vec![],
                Para("Private Self->Face note.".into()),
                t1,
            );
            assert!(
                matches!(out, NotifyFaceOutcome::Queued { target: FaceNoticeTarget::Internal, .. }),
                "{out:?}"
            );

            // Idempotent replay reports AlreadyQueued with Internal target.
            let replay = mind.notify_face(
                &inst,
                provenance(Faculty::Hands),
                Label("fn-int-1".into()),
                None,
                vec![],
                Para("Private Self->Face note.".into()),
                t2,
            );
            assert_eq!(
                replay,
                NotifyFaceOutcome::AlreadyQueued {
                    id: Label("fn-int-1".into()),
                    target: FaceNoticeTarget::Internal,
                    status: FaceNoticeStatus::Pending,
                }
            );

            // Conflicting content (including changing target or text) under the same id is refused.
            let conflict_text = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-int-1".into()),
                None,
                vec![],
                Para("Different text.".into()),
                t2,
            );
            assert!(matches!(
                conflict_text,
                NotifyFaceOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "id"
            ));
            let conflict_target = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-int-1".into()),
                Some(Short("#swarm:gamecult.org".into())),
                vec![],
                Para("Private Self->Face note.".into()),
                t2,
            );
            assert!(matches!(
                conflict_target,
                NotifyFaceOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. }) if field == "id"
            ));

            // pending_face_notices returns the Internal notice with target.room() == None.
            let pending = mind.pending_face_notices().unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].id.0, "fn-int-1");
            assert_eq!(pending[0].target, FaceNoticeTarget::Internal);
            assert_eq!(pending[0].target.room(), None);

            // Second pending Internal notice stays queued across reopen.
            let second = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label("fn-int-2".into()),
                None,
                vec![],
                Para("Second private note.".into()),
                t2,
            );
            assert!(matches!(
                second,
                NotifyFaceOutcome::Queued { target: FaceNoticeTarget::Internal, .. }
            ));

            // Ack only the first Internal notice.
            let ack = mind.ack_face_notices(
                &inst,
                provenance(Faculty::Member),
                vec![Label("fn-int-1".into())],
                t3,
            );
            assert!(matches!(
                ack,
                AckFaceNoticesOutcome::Acked { acked: 1, already_acked: 0, receipt_id: Some(_) }
            ));
        }

        // Reopen from disk: fn-int-2 remains pending with Internal target; fn-int-1 replays as Acked.
        let mut reopened = Mind::open(root.path(), &inst).unwrap();
        let pending = reopened.pending_face_notices().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id.0, "fn-int-2");
        assert_eq!(pending[0].target, FaceNoticeTarget::Internal);

        let replay_acked = reopened.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-int-1".into()),
            None,
            vec![],
            Para("Private Self->Face note.".into()),
            t3 + Duration::seconds(1),
        );
        assert_eq!(
            replay_acked,
            NotifyFaceOutcome::AlreadyQueued {
                id: Label("fn-int-1".into()),
                target: FaceNoticeTarget::Internal,
                status: FaceNoticeStatus::Acked,
            }
        );
    }

    #[test]
    fn resolve_target_refuses_blank_or_malformed_room_and_direct_origins() {
        let store = MemoryStore::new();
        let mut mind = seeded_over(&store);
        let inst = slug(INSTANCE);

        let blank_room_fu = admit_fu(
            &mut mind,
            "blank-room",
            Some(MemoryOrigin::Room {
                rooms: Short(" , ".into()),
                heard_from: vec![],
            }),
        );
        let blank_dm_fu = admit_fu(
            &mut mind,
            "blank-dm",
            Some(MemoryOrigin::Direct {
                room: Short("   ".into()),
                with: vec![Short("@alice:gamecult.org".into())],
            }),
        );
        let bad_room_fu = admit_fu(
            &mut mind,
            "bad-room",
            Some(MemoryOrigin::Room {
                rooms: Short("not-a-room".into()),
                heard_from: vec![],
            }),
        );
        let bad_dm_fu = admit_fu(
            &mut mind,
            "bad-dm",
            Some(MemoryOrigin::Direct {
                room: Short("not-a-dm".into()),
                with: vec![Short("@alice:gamecult.org".into())],
            }),
        );

        for (label, fu) in [
            ("fn-blank-room", blank_room_fu),
            ("fn-blank-dm", blank_dm_fu),
            ("fn-bad-room", bad_room_fu),
            ("fn-bad-dm", bad_dm_fu),
        ] {
            let outcome = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label(label.into()),
                None,
                vec![fu],
                Para("Must refuse, never downgrade to Internal.".into()),
                now(),
            );
            assert!(
                matches!(
                    outcome,
                    NotifyFaceOutcome::Refused(MindRefusal::SelectionInvalid { ref field, .. })
                        if field == "answers"
                ),
                "{label}: {outcome:?}"
            );
        }
    }

    #[test]
    fn corrupt_face_notice_row_fails_closed() {
        let store = MemoryStore::new();
        let mut mind = seeded_over(&store);
        let inst = slug(INSTANCE);
        mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-ok".into()),
            Some(Short("#swarm:gamecult.org".into())),
            vec![],
            Para("Hello.".into()),
            now(),
        );
        // Corrupt the stored payload in-memory.
        let env = mind
            .envelopes
            .get_mut(HuginnFaceNoticeEntry::TYPE)
            .unwrap()
            .get_mut("fn-ok")
            .unwrap();
        env.payload = vec![0xc1];
        assert!(matches!(mind.pending_face_notices(), Err(MindRefusal::Unavailable { .. })));
    }

    #[test]
    fn notify_face_clamps_created_at_ms_monotonically_under_backward_clock() {
        let store = MemoryStore::new();
        let mut mind = seeded_over(&store);
        let inst = slug(INSTANCE);
        let t0 = now();

        // Fill a full batch of FACE_NOTICE_BATCH_MAX notices with ascending wall clock.
        for i in 0..FACE_NOTICE_BATCH_MAX {
            let outcome = mind.notify_face(
                &inst,
                provenance(Faculty::SelfFaculty),
                Label(format!("fn-{i:03}")),
                None,
                vec![],
                Para(format!("Notice {i}")),
                t0 + Duration::seconds(i as i64),
            );
            assert!(matches!(outcome, NotifyFaceOutcome::Queued { .. }), "{outcome:?}");
        }

        // Wall clock rolls back 1 hour before t0: the new notice must still clamp
        // monotonically after every existing notice and must not jump ahead of the
        // older batch or displace an older notice past the 64-item cap.
        let rolled_back = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-late-rollback".into()),
            None,
            vec![],
            Para("Queued after backward NTP step.".into()),
            t0 - Duration::hours(1),
        );
        assert!(matches!(rolled_back, NotifyFaceOutcome::Queued { .. }), "{rolled_back:?}");

        let batch1 = mind.pending_face_notices().unwrap();
        assert_eq!(batch1.len(), FACE_NOTICE_BATCH_MAX);
        assert_eq!(batch1[0].id.0, "fn-000");
        assert_eq!(batch1[FACE_NOTICE_BATCH_MAX - 1].id.0, format!("fn-{:03}", FACE_NOTICE_BATCH_MAX - 1));
        assert!(
            batch1.iter().all(|n| n.id.0 != "fn-late-rollback"),
            "rolled-back notice must not jump ahead of older notices"
        );
        let max_before_rollback = batch1[FACE_NOTICE_BATCH_MAX - 1].created_at_ms;

        // Ack the first batch; fn-late-rollback now surfaces with strictly greater created_at_ms.
        let ack_ids: Vec<Label> = batch1.iter().map(|n| n.id.clone()).collect();
        let ack = mind.ack_face_notices(&inst, provenance(Faculty::Member), ack_ids, t0 + Duration::hours(1));
        assert!(matches!(ack, AckFaceNoticesOutcome::Acked { acked, .. } if acked as usize == FACE_NOTICE_BATCH_MAX));

        let batch2 = mind.pending_face_notices().unwrap();
        assert_eq!(batch2.len(), 1);
        assert_eq!(batch2[0].id.0, "fn-late-rollback");
        assert_eq!(batch2[0].created_at_ms, max_before_rollback + 1);

        // Even after acking fn-late-rollback, another notice with a backward clock clamps above it.
        let ack2 = mind.ack_face_notices(
            &inst,
            provenance(Faculty::Member),
            vec![Label("fn-late-rollback".into())],
            t0 + Duration::hours(1),
        );
        assert!(matches!(ack2, AckFaceNoticesOutcome::Acked { acked: 1, .. }));

        let after_ack = mind.notify_face(
            &inst,
            provenance(Faculty::SelfFaculty),
            Label("fn-after-ack-rollback".into()),
            None,
            vec![],
            Para("Still monotonic after ack.".into()),
            t0 - Duration::hours(2),
        );
        assert!(matches!(after_ack, NotifyFaceOutcome::Queued { .. }));
        let batch3 = mind.pending_face_notices().unwrap();
        assert_eq!(batch3.len(), 1);
        assert_eq!(batch3[0].id.0, "fn-after-ack-rollback");
        assert_eq!(batch3[0].created_at_ms, max_before_rollback + 2);
    }
}
