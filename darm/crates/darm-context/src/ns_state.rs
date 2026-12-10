//! Per-namespace in-memory state: blob entries, catalog rows and the indexes
//! the executor reads. Every structure is a function of the set of rows, so
//! ingest order never changes the catalog root or any query result.

use crate::catalog::{Affect, DocumentRow, Relation, RelationKind, SegmentId, SegmentRow};
use crate::reference::ContextId;
use crate::store::{CatalogEntry, Origin};
use darm_core::Hash32;
use darm_core::merkle;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

/// Most ids examined per index bucket when weaving relations.
pub const RELATION_SCAN: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct EntryRec {
    pub entry: CatalogEntry,
    pub origin: Origin,
    pub anchored: bool,
    /// `entry.digest()`, computed once: sync and head building read it for
    /// every entry on every request (hashing there would be an amplifier).
    pub digest: Hash32,
}

impl EntryRec {
    pub fn new(entry: CatalogEntry, origin: Origin, anchored: bool) -> Self {
        let digest = entry.digest();
        Self {
            entry,
            origin,
            anchored,
            digest,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct NsState {
    pub entries: BTreeMap<ContextId, EntryRec>,
    pub segments: BTreeMap<SegmentId, SegmentRow>,
    pub documents: BTreeMap<ContextId, DocumentRow>,
    by_time: BTreeSet<(u64, SegmentId)>,
    by_concept: BTreeMap<String, BTreeSet<SegmentId>>,
    by_participant: BTreeMap<String, BTreeSet<SegmentId>>,
    by_cell: BTreeMap<(i16, i16), BTreeSet<SegmentId>>,
    by_blob: BTreeMap<ContextId, BTreeSet<SegmentId>>,
    root_cache: Option<Hash32>,
}

fn cell(a: &Affect) -> (i16, i16) {
    (
        a.valence_milli.saturating_add(1000) / 250,
        a.activation_milli / 250,
    )
}

impl NsState {
    pub fn total_bytes(&self) -> u64 {
        self.entries
            .values()
            .fold(0u64, |acc, r| acc.saturating_add(r.entry.len))
    }

    pub fn insert_segment(&mut self, id: SegmentId, row: SegmentRow) -> bool {
        if self.segments.contains_key(&id) {
            return false;
        }
        self.by_time.insert((row.start_ms, id));
        for c in &row.concepts {
            self.by_concept.entry(c.clone()).or_default().insert(id);
        }
        for p in &row.participants {
            self.by_participant.entry(p.clone()).or_default().insert(id);
        }
        if let Some(a) = &row.affect {
            self.by_cell.entry(cell(a)).or_default().insert(id);
        }
        self.by_blob.entry(row.source.id).or_default().insert(id);
        self.segments.insert(id, row);
        self.root_cache = None;
        true
    }

    pub fn remove_segment(&mut self, id: &SegmentId) {
        let Some(row) = self.segments.remove(id) else {
            return;
        };
        self.by_time.remove(&(row.start_ms, *id));
        for c in &row.concepts {
            prune(&mut self.by_concept, c, id);
        }
        for p in &row.participants {
            prune(&mut self.by_participant, p, id);
        }
        if let Some(a) = &row.affect {
            prune(&mut self.by_cell, &cell(a), id);
        }
        prune(&mut self.by_blob, &row.source.id, id);
        self.root_cache = None;
    }

    pub fn insert_document(&mut self, row: DocumentRow) {
        self.documents.insert(row.id, row);
        self.root_cache = None;
    }

    /// Remove an entry and everything derived from the blob it names.
    pub fn remove_entry(&mut self, id: &ContextId) -> Option<EntryRec> {
        let rec = self.entries.remove(id)?;
        let segs: Vec<SegmentId> = self
            .by_blob
            .get(id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        for s in segs {
            self.remove_segment(&s);
        }
        if self.documents.remove(id).is_some() {
            self.root_cache = None;
        }
        Some(rec)
    }

    /// Merkle root over sorted segment ids then sorted document digests.
    pub fn catalog_root(&self) -> Hash32 {
        if let Some(r) = self.root_cache {
            return r;
        }
        self.compute_root()
    }

    /// Cached root; recomputed only after a mutation.
    pub fn refresh_root(&mut self) -> Hash32 {
        if let Some(r) = self.root_cache {
            return r;
        }
        let r = self.compute_root();
        self.root_cache = Some(r);
        r
    }

    fn compute_root(&self) -> Hash32 {
        let mut leaves: Vec<Hash32> = self.segments.keys().map(|s| s.0).collect();
        leaves.extend(self.documents.values().map(DocumentRow::digest));
        merkle::root(&leaves)
    }

    /// Entry digests sorted by blob id (the `blobs_root` leaves).
    pub fn entry_digests(&self) -> Vec<Hash32> {
        self.entries.values().map(|r| r.digest).collect()
    }

    pub fn time_range(&self, from: u64, to: u64) -> impl Iterator<Item = SegmentId> + '_ {
        let lo = Bound::Included((from, SegmentId(Hash32::ZERO)));
        let hi = Bound::Included((to, SegmentId(Hash32([0xff; 32]))));
        self.by_time.range((lo, hi)).map(|(_, id)| *id)
    }

    pub fn with_concept(&self, concept: &str) -> Option<&BTreeSet<SegmentId>> {
        self.by_concept.get(concept)
    }

    /// Typed neighbours of one segment, computed from the current row set:
    /// ordered `(weight desc, id asc)`, at most `limit`.
    pub fn relations_of(&self, seg: &SegmentId, kind: RelationKind, limit: usize) -> Vec<Relation> {
        let Some(row) = self.segments.get(seg) else {
            return Vec::new();
        };
        let mut found: BTreeMap<SegmentId, u16> = BTreeMap::new();
        match kind {
            RelationKind::TemporalAdjacency => self.temporal(seg, row, &mut found),
            RelationKind::CoOccurrence => self.cooccur(seg, row, &mut found),
            RelationKind::ThematicCohesion => self.thematic(seg, row, &mut found),
            RelationKind::AffectiveResonance => self.affective(seg, row, &mut found),
        }
        let mut rels: Vec<Relation> = found
            .into_iter()
            .filter(|(_, w)| *w > 0)
            .map(|(to, weight_milli)| Relation {
                kind,
                from: *seg,
                to,
                weight_milli,
            })
            .collect();
        rels.sort_by(|a, b| b.weight_milli.cmp(&a.weight_milli).then(a.to.cmp(&b.to)));
        rels.truncate(limit);
        rels
    }

    fn temporal(&self, seg: &SegmentId, row: &SegmentRow, out: &mut BTreeMap<SegmentId, u16>) {
        let key = (row.start_ms, *seg);
        let prev = self.by_time.range(..key).next_back();
        let next = self
            .by_time
            .range((Bound::Excluded(key), Bound::Unbounded))
            .next();
        for (at, id) in prev.into_iter().chain(next) {
            let gap = at.abs_diff(row.start_ms);
            let w = 60_000u64.saturating_mul(1000) / 60_000u64.saturating_add(gap).max(1);
            out.insert(*id, u16::try_from(w.min(1000)).unwrap_or(1000));
        }
    }

    fn cooccur(&self, seg: &SegmentId, row: &SegmentRow, out: &mut BTreeMap<SegmentId, u16>) {
        let total = u64::try_from(row.participants.len().max(1)).unwrap_or(1);
        let mut shared: BTreeMap<SegmentId, u64> = BTreeMap::new();
        for p in &row.participants {
            for id in self
                .by_participant
                .get(p)
                .into_iter()
                .flatten()
                .take(RELATION_SCAN)
            {
                if id != seg {
                    {
                        let n = shared.entry(*id).or_default();
                        *n = n.saturating_add(1);
                    }
                }
            }
        }
        for (id, n) in shared {
            out.insert(
                id,
                u16::try_from((n.saturating_mul(1000) / total).min(1000)).unwrap_or(1000),
            );
        }
    }

    fn thematic(&self, seg: &SegmentId, row: &SegmentRow, out: &mut BTreeMap<SegmentId, u16>) {
        let mut shared: BTreeMap<SegmentId, u64> = BTreeMap::new();
        for c in &row.concepts {
            for id in self
                .by_concept
                .get(c)
                .into_iter()
                .flatten()
                .take(RELATION_SCAN)
            {
                if id != seg {
                    {
                        let n = shared.entry(*id).or_default();
                        *n = n.saturating_add(1);
                    }
                }
            }
        }
        for (id, n) in shared {
            let other = self.segments.get(&id).map_or(0, |r| r.concepts.len());
            let denom = u64::try_from(row.concepts.len().max(other).max(1)).unwrap_or(1);
            out.insert(
                id,
                u16::try_from((n.saturating_mul(1000) / denom).min(1000)).unwrap_or(1000),
            );
        }
    }

    fn affective(&self, seg: &SegmentId, row: &SegmentRow, out: &mut BTreeMap<SegmentId, u16>) {
        let Some(a) = row.affect else {
            return;
        };
        for id in self
            .by_cell
            .get(&cell(&a))
            .into_iter()
            .flatten()
            .take(RELATION_SCAN)
        {
            if id == seg {
                continue;
            }
            let Some(b) = self.segments.get(id).and_then(|r| r.affect) else {
                continue;
            };
            let d = i64::from(a.valence_milli)
                .abs_diff(i64::from(b.valence_milli))
                .saturating_add(
                    i64::from(a.activation_milli).abs_diff(i64::from(b.activation_milli)),
                );
            let d = i64::try_from(d).unwrap_or(i64::MAX);
            let w = 1000i64.saturating_sub(d.min(1000)).max(0);
            out.insert(*id, u16::try_from(w).unwrap_or(0));
        }
    }
}

fn prune<K: Ord + Clone, V: Ord>(map: &mut BTreeMap<K, BTreeSet<V>>, key: &K, id: &V) {
    let empty = match map.get_mut(key) {
        Some(set) => {
            set.remove(id);
            set.is_empty()
        }
        None => false,
    };
    if empty {
        map.remove(key);
    }
}
