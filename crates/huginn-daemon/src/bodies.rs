//! The deferred bodies: answers too large for one send, held for the client to
//! fetch chunk by chunk. Ephemeral transport state, never a document store and
//! never world truth: it is lost when the process exits, and a client that
//! finds a body gone asks the operation again.
//!
//! Identity is the manifest's `contentHash`, so the same bytes deferred twice
//! are one body. Chunking, hashing and the manifest are `cultnet-rs`'s; what is
//! owned here is only how long and how much is kept.
//!
//! A body expires when it has been untouched for the TTL, where retaining it
//! again and serving any of its chunks both touch it. When the stored bytes
//! exceed the budget the body touched longest ago is evicted first. A chunk
//! that two bodies share is stored once and lives until the last of them goes.
//! Time is an argument (`Instant`, monotonic), so nothing here reads a clock
//! and NTP wall-clock steps can neither prematurely drop active deferred
//! fetches nor pin the budget indefinitely.
//!
//! Limit: there is no per-session or per-peer budget, so any client can evict
//! another client's body mid-fetch: four 64 MiB reads flush the 256 MiB store,
//! and the loser's next chunk is answered `found: false`. That is acceptable
//! for the organ's trusted WireGuard clients, where an instance identity is
//! declared attribution and not authentication.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use cultnet_rs::{CultMeshCdnArtifactManifest, CultMeshCdnChunk};

/// The size of one chunk of a deferred body. Four fit one send with room for a
/// control-plane answer beside them on the same session.
pub const DEFERRED_CHUNK_BYTES: usize = 256 * 1024;
/// What the daemon keeps across all deferred bodies.
pub const DEFERRED_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

struct Chunk {
    bytes: Vec<u8>,
    /// The content hashes of the retained bodies that reference this chunk.
    owners: BTreeSet<String>,
}

struct Body {
    chunk_hashes: BTreeSet<String>,
    touched_at: Cell<Instant>,
    /// Orders touches when the clock does not: the largest is the newest.
    touch_order: Cell<u64>,
}

pub struct DeferredBodies {
    budget: u64,
    ttl: Duration,
    chunks: HashMap<String, Chunk>,
    bodies: HashMap<String, Body>,
    stored: u64,
    touches: Cell<u64>,
}

impl DeferredBodies {
    pub fn new(budget: u64, ttl: Duration) -> Self {
        Self {
            budget,
            ttl,
            chunks: HashMap::new(),
            bodies: HashMap::new(),
            stored: 0,
            touches: Cell::new(0),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.bodies.is_empty()
    }

    /// Bytes held: each distinct chunk once.
    #[cfg(test)]
    pub fn stored_bytes(&self) -> u64 {
        self.stored
    }

    #[cfg(test)]
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// Holds a body, or, when its bytes are already held, touches it and
    /// stores nothing. Then evicts, least recently touched first, while the
    /// stored bytes exceed the budget and another body could be evicted
    /// instead: the body just retained is the last to go, and one that alone
    /// exceeds the budget is kept whole.
    pub fn retain(&mut self, manifest: &CultMeshCdnArtifactManifest, chunks: Vec<CultMeshCdnChunk>, now: Instant) {
        let content_hash = manifest.content_hash.clone();
        if let Some(body) = self.bodies.get(&content_hash) {
            self.touch(body, now);
            return;
        }
        let mut chunk_hashes = BTreeSet::new();
        for chunk in chunks {
            chunk_hashes.insert(chunk.chunk_hash.clone());
            let held = self.chunks.entry(chunk.chunk_hash).or_insert_with(|| {
                self.stored += chunk.payload.len() as u64;
                Chunk { bytes: chunk.payload, owners: BTreeSet::new() }
            });
            held.owners.insert(content_hash.clone());
        }
        let body = Body { chunk_hashes, touched_at: Cell::new(now), touch_order: Cell::new(0) };
        self.touch(&body, now);
        self.bodies.insert(content_hash, body);
        while self.stored > self.budget && self.bodies.len() > 1 {
            let oldest = self
                .bodies
                .iter()
                .min_by_key(|(_, body)| body.touch_order.get())
                .map(|(hash, _)| hash.clone())
                .expect("more than one body is held");
            self.drop_body(&oldest);
        }
    }

    /// One chunk's bytes by its normalised hash, touching every body that
    /// references it. Serving a chunk is what keeps its body alive.
    pub fn chunk(&self, hash: &str, now: Instant) -> Option<&[u8]> {
        let chunk = self.chunks.get(hash)?;
        for owner in &chunk.owners {
            self.touch(&self.bodies[owner], now);
        }
        Some(&chunk.bytes)
    }

    /// Drops every body untouched for the TTL as of monotonic `now`. An
    /// earlier instant than the last touch expires nothing.
    pub fn expire(&mut self, now: Instant) {
        let expired: Vec<String> = self
            .bodies
            .iter()
            .filter(|(_, body)| now.saturating_duration_since(body.touched_at.get()) >= self.ttl)
            .map(|(hash, _)| hash.clone())
            .collect();
        for hash in expired {
            self.drop_body(&hash);
        }
    }

    fn touch(&self, body: &Body, now: Instant) {
        body.touched_at.set(now);
        self.touches.set(self.touches.get() + 1);
        body.touch_order.set(self.touches.get());
    }

    fn drop_body(&mut self, content_hash: &str) {
        let Some(body) = self.bodies.remove(content_hash) else { return };
        for hash in body.chunk_hashes {
            let chunk = self.chunks.get_mut(&hash).expect("a retained body's chunks are held");
            chunk.owners.remove(content_hash);
            if chunk.owners.is_empty() {
                self.stored -= chunk.bytes.len() as u64;
                self.chunks.remove(&hash);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cultnet_rs::pack_content;
    use huginn_mind::MAX_DEFERRED_BODY_BYTES;

    /// The three numbers a client author is told, spelled out: a chunk of
    /// 256 KiB, a largest deferred body of 64 MiB, a budget of 256 MiB that
    /// holds at least one whole body.
    #[test]
    fn the_deferral_constants_are_the_documented_numbers() {
        assert_eq!(DEFERRED_CHUNK_BYTES, 262_144);
        assert_eq!(MAX_DEFERRED_BODY_BYTES, 67_108_864);
        assert_eq!(DEFERRED_BUDGET_BYTES, 268_435_456);
    }

    fn origin() -> Instant {
        Instant::now()
    }

    fn at(origin: Instant, seconds: u64) -> Instant {
        origin + Duration::from_secs(seconds)
    }

    /// A body of `pieces` chunks of 4 bytes each, distinct per `tag`.
    fn body(tag: u8, pieces: usize) -> (CultMeshCdnArtifactManifest, Vec<CultMeshCdnChunk>) {
        let mut bytes = Vec::new();
        for piece in 0..pieces {
            bytes.extend_from_slice(&[tag, piece as u8, 7, 7]);
        }
        pack_content("t", "package", "", "", "", &bytes, 4).unwrap()
    }

    fn held(store: &DeferredBodies, manifest: &CultMeshCdnArtifactManifest, now: Instant) -> bool {
        manifest.chunks.iter().all(|chunk| store.chunk(&chunk.chunk_hash, now).is_some())
    }

    const TTL: Duration = Duration::from_secs(60);

    /// The same bytes deferred twice are one body, counted once; serving a
    /// chunk slides the expiry; an untouched body is gone exactly at the TTL.
    #[test]
    fn retention_is_idempotent_and_sliding() {
        let origin = origin();
        let mut store = DeferredBodies::new(1_000, TTL);
        let (manifest, chunks) = body(1, 3);
        store.retain(&manifest, chunks.clone(), at(origin, 0));
        store.retain(&manifest, chunks, at(origin, 1));
        assert_eq!((store.body_count(), store.stored_bytes()), (1, 12), "one body, its bytes counted once");

        // Retaining again at t=1 touched it, so it lives to t=61, not t=60.
        store.expire(at(origin, 60));
        assert_eq!(store.body_count(), 1, "the second retain refreshed it");
        // Serving a chunk at t=60 touches it, so t=119 is inside a fresh TTL.
        assert!(store.chunk(&manifest.chunks[0].chunk_hash, at(origin, 60)).is_some());
        store.expire(at(origin, 119));
        assert_eq!(store.body_count(), 1, "serving a chunk slid the expiry");
        store.expire(at(origin, 120));
        assert_eq!((store.body_count(), store.stored_bytes()), (0, 0), "untouched for the TTL is gone");

        // An untouched body is gone at the TTL and not before it.
        let (other, chunks) = body(2, 1);
        store.retain(&other, chunks, at(origin, 200));
        store.expire(at(origin, 259));
        assert_eq!(store.body_count(), 1);
        store.expire(at(origin, 260));
        assert_eq!(store.body_count(), 0);
    }

    /// An earlier instant than the last touch expires nothing (saturating).
    #[test]
    fn a_clock_behind_the_last_touch_expires_nothing() {
        let origin = origin();
        let mut store = DeferredBodies::new(1_000, TTL);
        let (manifest, chunks) = body(1, 1);
        store.retain(&manifest, chunks, at(origin, 100));
        store.expire(at(origin, 0));
        assert_eq!(store.body_count(), 1);
    }

    /// Over the budget the body touched longest ago goes first, not the
    /// newest and not the first inserted, and a chunk two bodies share stays
    /// while either lives.
    #[test]
    fn eviction_is_least_recently_touched_and_bounded_in_bytes() {
        let origin = origin();
        // Budget 12 bytes: three chunks of 4.
        let mut store = DeferredBodies::new(12, TTL);
        let (a, chunks_a) = body(1, 1);
        let (b, chunks_b) = body(2, 1);
        let (c, chunks_c) = body(3, 1);
        store.retain(&a, chunks_a, at(origin, 0));
        store.retain(&b, chunks_b, at(origin, 1));
        // The oldest-inserted body is touched last, so insertion order and
        // recency disagree about who goes.
        assert!(store.chunk(&a.chunks[0].chunk_hash, at(origin, 2)).is_some());
        store.retain(&c, chunks_c, at(origin, 3));
        assert_eq!(store.stored_bytes(), 12);
        let (d, chunks_d) = body(4, 1);
        store.retain(&d, chunks_d, at(origin, 4));
        assert_eq!(store.stored_bytes(), 12, "bounded by the budget");
        assert!(!held(&store, &b, at(origin, 5)), "the least recently touched went");
        assert!(held(&store, &a, at(origin, 5)) && held(&store, &c, at(origin, 5)) && held(&store, &d, at(origin, 5)));

        // A shared chunk survives its first owner.
        let mut store = DeferredBodies::new(12, TTL);
        let (x, chunks_x) = body(5, 2); // chunks x0 x1
        store.retain(&x, chunks_x, at(origin, 0));
        let (y, mut chunks_y) = body(6, 1); // chunk y0, plus x1 shared
        let mut manifest_y = y.clone();
        manifest_y.content_hash = "shared-owner".into();
        chunks_y.push(CultMeshCdnChunk {
            chunk_hash: x.chunks[1].chunk_hash.clone(),
            payload: vec![5, 1, 7, 7],
        });
        store.retain(&manifest_y, chunks_y, at(origin, 1));
        assert_eq!(store.stored_bytes(), 12, "the shared chunk is stored once");
        // Evict x (older): its private chunk goes, the shared one stays.
        let (z, chunks_z) = body(7, 1);
        store.retain(&z, chunks_z, at(origin, 2));
        assert_eq!(store.body_count(), 2, "x was evicted");
        assert!(store.chunk(&x.chunks[0].chunk_hash, at(origin, 3)).is_none(), "x's private chunk is gone");
        assert!(store.chunk(&x.chunks[1].chunk_hash, at(origin, 3)).is_some(), "the shared chunk lives with y");
    }

    /// A body that alone exceeds the budget is kept whole rather than
    /// evicting itself, so a manifest handed out is never a lie.
    #[test]
    fn a_body_over_the_budget_by_itself_is_kept() {
        let origin = origin();
        let mut store = DeferredBodies::new(4, TTL);
        let (manifest, chunks) = body(1, 3);
        store.retain(&manifest, chunks, at(origin, 0));
        assert!(held(&store, &manifest, at(origin, 0)));
    }
}
