//! The database handle.

use crate::error::{Result, VectorError};
use crate::limits::{MAX_ATTRS, MAX_COLLECTIONS, MAX_EXPORT_BATCH, MAX_IMPORT_BATCH, VectorLimits};
use crate::path::CollectionPath;
use crate::record::{RecordBody, RecordId, valid_attr_key, valid_attr_value};
use crate::space::SpaceSpec;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::path::PathBuf;

/// Derived-index policy. Not committed. `flat_max` is also the largest
/// collection a multi-vector scan may cover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexPolicy {
    /// Largest collection searched flat (at most the record ceiling).
    pub flat_max: usize,
    /// Reserved for IVF (not implemented); `1..=1024`.
    pub ivf_nlist_max: u32,
    /// Reserved for IVF (not implemented); at least 1.
    pub nprobe: u16,
}

impl Default for IndexPolicy {
    fn default() -> Self {
        Self {
            flat_max: 4096,
            ivf_nlist_max: 1024,
            nprobe: 8,
        }
    }
}

/// What one collection level declares. Untrusted when it comes from a caller
/// or from a replayed log: `create_collection` validates every field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct CollectionSpec {
    /// Only spaces added at this level.
    #[serde(default)]
    pub spaces: Vec<SpaceSpec>,
    /// Attributes every record here inherits unless it sets its own.
    #[serde(default)]
    pub default_attrs: BTreeMap<String, String>,
    /// Index policy.
    #[serde(default)]
    pub index: IndexPolicy,
}

/// Spaces and default attributes of a collection after inheritance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSpec {
    /// Collection this spec is for.
    pub path: CollectionPath,
    /// Spaces by name, ancestors first.
    pub spaces: BTreeMap<String, SpaceSpec>,
    /// Default attributes, nearest ancestor wins.
    pub default_attrs: BTreeMap<String, String>,
}

/// Result of an upsert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertOutcome {
    /// Id of the stored record.
    pub id: RecordId,
    /// Id it replaced; `None` for a new key or an identical re-upsert.
    pub replaced: Option<RecordId>,
}

/// Size counters (read only).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbStats {
    /// Collections at all depths.
    pub collections: usize,
    /// Records at all depths.
    pub records: u64,
    /// Canonical bytes of all records.
    pub bytes: u64,
    /// Always 0 in this version (no derived index).
    pub indexed_collections: usize,
}

/// Result of an import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// New keys stored.
    pub added: u64,
    /// Existing keys replaced with different content.
    pub replaced: u64,
    /// Records identical to what was stored.
    pub skipped: u64,
}

/// One stored record with its precomputed id and canonical size.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub id: RecordId,
    pub body: RecordBody,
    pub size: u64,
}

/// One collection node: own spec, records by key, ids in ascending order.
#[derive(Debug, Clone)]
pub(crate) struct Coll {
    pub spec: CollectionSpec,
    pub records: BTreeMap<String, Stored>,
    pub by_id: BTreeMap<RecordId, String>,
}

/// A fully validated mutation. [`VectorDb::apply`] cannot fail on it.
#[derive(Debug, Clone)]
pub(crate) enum Op {
    Create {
        path: CollectionPath,
        spec: CollectionSpec,
    },
    Drop {
        path: CollectionPath,
    },
    Upsert {
        path: CollectionPath,
        body: RecordBody,
        id: RecordId,
        size: u64,
    },
    Remove {
        path: CollectionPath,
        key: String,
    },
}

/// Vector database. All mutation takes `&mut self`; the caller serialises.
///
/// Everything stored is hostile-input-validated before it is applied, and in
/// persistent mode a mutation is appended to the log BEFORE it changes memory,
/// so a failed write leaves the state unchanged.
#[derive(Debug)]
pub struct VectorDb {
    pub(crate) limits: VectorLimits,
    pub(crate) dir: Option<PathBuf>,
    pub(crate) colls: BTreeMap<CollectionPath, Coll>,
    pub(crate) total_bytes: u64,
    pub(crate) log: Option<crate::store::Log>,
}

fn invalid_space(msg: &str) -> VectorError {
    VectorError::InvalidSpace(msg.to_string())
}

fn check_attrs(attrs: &BTreeMap<String, String>) -> Result<()> {
    if attrs.len() > MAX_ATTRS {
        return Err(VectorError::LimitExceeded("default attrs"));
    }
    for (k, v) in attrs {
        if !valid_attr_key(k) || !valid_attr_value(v) {
            return Err(invalid_space("default attr"));
        }
    }
    Ok(())
}

impl IndexPolicy {
    fn validate(&self) -> Result<()> {
        if self.nprobe == 0 || self.ivf_nlist_max == 0 || self.ivf_nlist_max > 1024 {
            return Err(invalid_space("index policy"));
        }
        if self.flat_max > VectorLimits::HARD.max_records_per_collection {
            return Err(VectorError::LimitExceeded("flat_max"));
        }
        Ok(())
    }
}

impl VectorDb {
    pub(crate) fn empty(limits: VectorLimits) -> Self {
        Self {
            limits,
            dir: None,
            colls: BTreeMap::new(),
            total_bytes: 0,
            log: None,
        }
    }

    /// The (clamped) limits in force.
    pub fn limits(&self) -> &VectorLimits {
        &self.limits
    }

    /// Data directory, `None` for an in-memory database.
    pub fn dir(&self) -> Option<&PathBuf> {
        self.dir.as_ref()
    }

    /// Create a collection under an existing parent. Spaces and default
    /// attributes are inherited; re-declaring an inherited space is allowed
    /// only when byte-identical. Creating an identical collection again is a
    /// no-op; a different spec at an existing path is refused.
    ///
    /// Threat model: `path` and `spec` are hostile. Depth, children per node,
    /// total collections, spaces and attrs are all bounded.
    pub fn create_collection(&mut self, path: &CollectionPath, spec: CollectionSpec) -> Result<()> {
        match self.prepare_create(path, spec)? {
            Some(op) => self.commit(op),
            None => Ok(()),
        }
    }

    /// Drops the subtree; returns records removed. Destructive: the caller
    /// must authorise it. Logged before it is applied.
    pub fn drop_collection(&mut self, path: &CollectionPath) -> Result<u64> {
        if !self.colls.contains_key(path) {
            return Err(VectorError::NotFound(path.as_str().to_string()));
        }
        let removed: u64 = self
            .colls
            .iter()
            .filter(|(p, _)| path.is_ancestor_of(p))
            .map(|(_, c)| c.records.len() as u64)
            .sum();
        self.commit(Op::Drop { path: path.clone() })?;
        Ok(removed)
    }

    /// Sorted.
    pub fn collections(&self) -> Vec<CollectionPath> {
        self.colls.keys().cloned().collect()
    }

    /// Effective spaces and default attrs of `path` (ancestors first). Read
    /// only; fails closed with `NotFound` if an ancestor is missing.
    pub fn effective_spec(&self, path: &CollectionPath) -> Result<EffectiveSpec> {
        let mut spaces = BTreeMap::new();
        let mut default_attrs = BTreeMap::new();
        let mut prefix = String::new();
        for segment in path.segments() {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            let node = CollectionPath::parse(&prefix)?;
            let coll = self
                .colls
                .get(&node)
                .ok_or_else(|| VectorError::NotFound(prefix.clone()))?;
            for space in &coll.spec.spaces {
                spaces.insert(space.name.clone(), space.clone());
            }
            for (k, v) in &coll.spec.default_attrs {
                default_attrs.insert(k.clone(), v.clone());
            }
        }
        Ok(EffectiveSpec {
            path: path.clone(),
            spaces,
            default_attrs,
        })
    }

    fn children_of(&self, parent: &CollectionPath) -> usize {
        let prefix = format!("{}/", parent.as_str());
        self.colls
            .keys()
            .filter(|k| {
                k.as_str()
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| !rest.contains('/'))
            })
            .count()
    }

    pub(crate) fn prepare_create(
        &self,
        path: &CollectionPath,
        spec: CollectionSpec,
    ) -> Result<Option<Op>> {
        if let Some(existing) = self.colls.get(path) {
            return if existing.spec == spec {
                Ok(None)
            } else {
                Err(invalid_space("collection exists with a different spec"))
            };
        }
        spec.index.validate()?;
        check_attrs(&spec.default_attrs)?;
        let mut own = BTreeSet::new();
        for space in &spec.spaces {
            space.validate(&self.limits)?;
            if !own.insert(space.name.as_str()) {
                return Err(invalid_space("duplicate space name"));
            }
        }
        if self.colls.len() >= MAX_COLLECTIONS {
            return Err(VectorError::LimitExceeded("collections"));
        }
        let mut inherited = EffectiveSpec {
            path: path.clone(),
            spaces: BTreeMap::new(),
            default_attrs: BTreeMap::new(),
        };
        if let Some(parent) = path.parent() {
            if !self.colls.contains_key(&parent) {
                return Err(VectorError::NotFound(parent.as_str().to_string()));
            }
            if self.children_of(&parent) >= CollectionPath::MAX_CHILDREN {
                return Err(VectorError::LimitExceeded("children per collection"));
            }
            inherited = self.effective_spec(&parent)?;
        }
        for space in &spec.spaces {
            match inherited.spaces.get(&space.name) {
                Some(old) if old != space => {
                    return Err(invalid_space("inherited space redeclared differently"));
                }
                _ => {
                    inherited.spaces.insert(space.name.clone(), space.clone());
                }
            }
        }
        if inherited.spaces.len() > self.limits.max_spaces {
            return Err(VectorError::LimitExceeded("spaces per collection"));
        }
        inherited.default_attrs.extend(spec.default_attrs.clone());
        if inherited.default_attrs.len() > MAX_ATTRS {
            return Err(VectorError::LimitExceeded("effective default attrs"));
        }
        Ok(Some(Op::Create {
            path: path.clone(),
            spec,
        }))
    }

    /// Validate and compute id and size; `None` op means "nothing changes".
    pub(crate) fn prepare_upsert(
        &self,
        path: &CollectionPath,
        body: RecordBody,
    ) -> Result<(Option<Op>, UpsertOutcome)> {
        let coll = self
            .colls
            .get(path)
            .ok_or_else(|| VectorError::NotFound(path.as_str().to_string()))?;
        let spec = self.effective_spec(path)?;
        let body = body.normalised()?;
        body.validate(&spec, &self.limits)?;
        let canonical = body.canonical()?;
        let id = body.id()?;
        let size = canonical.len() as u64;
        let old = coll.records.get(&body.key);
        if old.is_none() && coll.records.len() >= self.limits.max_records_per_collection {
            return Err(VectorError::LimitExceeded("records per collection"));
        }
        let old_size = old.map_or(0, |o| o.size);
        let new_total = self
            .total_bytes
            .saturating_sub(old_size)
            .saturating_add(size);
        if new_total > self.limits.max_total_bytes {
            return Err(VectorError::LimitExceeded("total vector bytes"));
        }
        if old.is_some_and(|o| o.id == id) {
            return Ok((None, UpsertOutcome { id, replaced: None }));
        }
        let outcome = UpsertOutcome {
            id,
            replaced: old.map(|o| o.id),
        };
        let op = Op::Upsert {
            path: path.clone(),
            body,
            id,
            size,
        };
        Ok((Some(op), outcome))
    }

    /// Append to the log (when persistent), then apply to memory.
    pub(crate) fn commit(&mut self, op: Op) -> Result<()> {
        if let Some(log) = self.log.as_mut() {
            log.append(&crate::store::encode_op(&op)?)?;
        }
        self.apply(op);
        Ok(())
    }

    /// Apply a validated op. Infallible by construction: a missing collection
    /// (impossible after `prepare_*`) is ignored instead of panicking.
    pub(crate) fn apply(&mut self, op: Op) {
        match op {
            Op::Create { path, spec } => {
                self.colls.insert(
                    path,
                    Coll {
                        spec,
                        records: BTreeMap::new(),
                        by_id: BTreeMap::new(),
                    },
                );
            }
            Op::Drop { path } => {
                let doomed: Vec<CollectionPath> = self
                    .colls
                    .keys()
                    .filter(|p| path.is_ancestor_of(p))
                    .cloned()
                    .collect();
                for p in doomed {
                    if let Some(coll) = self.colls.remove(&p) {
                        let bytes: u64 = coll.records.values().map(|r| r.size).sum();
                        self.total_bytes = self.total_bytes.saturating_sub(bytes);
                    }
                }
            }
            Op::Upsert {
                path,
                body,
                id,
                size,
            } => self.apply_upsert(&path, body, id, size),
            Op::Remove { path, key } => {
                if let Some(coll) = self.colls.get_mut(&path)
                    && let Some(old) = coll.records.remove(&key)
                {
                    coll.by_id.remove(&old.id);
                    self.total_bytes = self.total_bytes.saturating_sub(old.size);
                }
            }
        }
    }

    fn apply_upsert(&mut self, path: &CollectionPath, body: RecordBody, id: RecordId, size: u64) {
        let Some(coll) = self.colls.get_mut(path) else {
            return;
        };
        let key = body.key.clone();
        let stored = Stored { id, body, size };
        if let Some(old) = coll.records.insert(key.clone(), stored) {
            coll.by_id.remove(&old.id);
            self.total_bytes = self.total_bytes.saturating_sub(old.size);
        }
        coll.by_id.insert(id, key);
        self.total_bytes = self.total_bytes.saturating_add(size);
    }

    /// Insert or replace the record with `body.key`. The body is normalised
    /// (`-0.0`, sparse zeros), validated against the collection's effective
    /// spec and the limits, then persisted and applied.
    ///
    /// Untrusted: `body`. Bounded by record, collection and total byte limits.
    pub fn upsert(&mut self, path: &CollectionPath, body: RecordBody) -> Result<UpsertOutcome> {
        let (op, outcome) = self.prepare_upsert(path, body)?;
        if let Some(op) = op {
            self.commit(op)?;
        }
        Ok(outcome)
    }

    /// Remove `key`; returns its id, or `None` when absent. Logged before it
    /// is applied.
    pub fn remove(&mut self, path: &CollectionPath, key: &str) -> Result<Option<RecordId>> {
        let coll = self
            .colls
            .get(path)
            .ok_or_else(|| VectorError::NotFound(path.as_str().to_string()))?;
        let Some(old) = coll.records.get(key) else {
            return Ok(None);
        };
        let id = old.id;
        self.commit(Op::Remove {
            path: path.clone(),
            key: key.to_string(),
        })?;
        Ok(Some(id))
    }

    /// Clone of the stored record, if any. Read only.
    pub fn get(&self, path: &CollectionPath, key: &str) -> Result<Option<RecordBody>> {
        let coll = self
            .colls
            .get(path)
            .ok_or_else(|| VectorError::NotFound(path.as_str().to_string()))?;
        Ok(coll.records.get(key).map(|r| r.body.clone()))
    }

    /// Ascending `RecordId`, `limit <= 256`; pass the last id as `after` to page.
    /// Read only. Returns stored bodies, so the caller decides who may see them.
    pub fn export_records(
        &self,
        path: &CollectionPath,
        after: Option<RecordId>,
        limit: usize,
    ) -> Result<Vec<RecordBody>> {
        if limit > MAX_EXPORT_BATCH {
            return Err(VectorError::LimitExceeded("export batch"));
        }
        let coll = self
            .colls
            .get(path)
            .ok_or_else(|| VectorError::NotFound(path.as_str().to_string()))?;
        let lower = after.map_or(Bound::Unbounded, Bound::Excluded);
        let mut out = Vec::with_capacity(limit.min(coll.by_id.len()));
        for (_, key) in coll.by_id.range((lower, Bound::Unbounded)).take(limit) {
            if let Some(stored) = coll.records.get(key) {
                out.push(stored.body.clone());
            }
        }
        Ok(out)
    }

    /// Validates every record first (nothing is applied if one is invalid or
    /// the batch could not fit), then upserts in caller order, so the last
    /// occurrence of a key wins. At most 10 000 records per call.
    ///
    /// SECURITY: validation is all-or-nothing, but the apply phase is not
    /// transactional against I/O failure: if a log append fails part-way, the
    /// earlier records stay applied and the error is returned (the store then
    /// remains consistent: each applied record is also logged).
    ///
    /// Threat model: records come from an untrusted peer or file.
    pub fn import_records(
        &mut self,
        path: &CollectionPath,
        records: Vec<RecordBody>,
    ) -> Result<ImportReport> {
        if records.len() > MAX_IMPORT_BATCH {
            return Err(VectorError::LimitExceeded("import batch"));
        }
        let coll = self
            .colls
            .get(path)
            .ok_or_else(|| VectorError::NotFound(path.as_str().to_string()))?;
        let spec = self.effective_spec(path)?;
        let mut prepared = Vec::with_capacity(records.len());
        let mut new_bytes = 0u64;
        for body in records {
            let body = body.normalised()?;
            body.validate(&spec, &self.limits)?;
            new_bytes = new_bytes.saturating_add(body.canonical()?.len() as u64);
            prepared.push(body);
        }
        let fits_count = coll.records.len().saturating_add(prepared.len())
            <= self.limits.max_records_per_collection;
        let fits_bytes = self.total_bytes.saturating_add(new_bytes) <= self.limits.max_total_bytes;
        if !fits_count || !fits_bytes {
            // Conservative: assumes every record is new.
            return Err(VectorError::LimitExceeded("import would exceed limits"));
        }
        let mut report = ImportReport::default();
        for body in prepared {
            let (op, outcome) = self.prepare_upsert(path, body)?;
            match (op, outcome.replaced) {
                (None, _) => report.skipped = report.skipped.saturating_add(1),
                (Some(op), replaced) => {
                    self.commit(op)?;
                    if replaced.is_some() {
                        report.replaced = report.replaced.saturating_add(1);
                    } else {
                        report.added = report.added.saturating_add(1);
                    }
                }
            }
        }
        Ok(report)
    }

    /// Counters; O(collections).
    pub fn stats(&self) -> DbStats {
        DbStats {
            collections: self.colls.len(),
            records: self.colls.values().map(|c| c.records.len() as u64).sum(),
            bytes: self.total_bytes,
            indexed_collections: 0,
        }
    }
}
