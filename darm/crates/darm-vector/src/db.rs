//! The database handle.

use crate::commit::{Commitment, RecordProof};
use crate::error::{Result, VectorError};
use crate::limits::VectorLimits;
use crate::path::CollectionPath;
use crate::query::{Hit, Query};
use crate::record::{RecordBody, RecordId};
use crate::space::SpaceSpec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexPolicy {
    pub flat_max: usize,
    pub ivf_nlist_max: u32,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct CollectionSpec {
    /// Only spaces added at this level.
    #[serde(default)]
    pub spaces: Vec<SpaceSpec>,
    #[serde(default)]
    pub default_attrs: BTreeMap<String, String>,
    #[serde(default)]
    pub index: IndexPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSpec {
    pub path: CollectionPath,
    pub spaces: BTreeMap<String, SpaceSpec>,
    pub default_attrs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertOutcome {
    pub id: RecordId,
    pub replaced: Option<RecordId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbStats {
    pub collections: usize,
    pub records: u64,
    pub bytes: u64,
    pub indexed_collections: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub added: u64,
    pub replaced: u64,
    pub skipped: u64,
}

/// Vector database. All mutation takes `&mut self`; the caller serialises.
#[derive(Debug)]
pub struct VectorDb {
    limits: VectorLimits,
    dir: Option<PathBuf>,
}

impl VectorDb {
    /// `None` opens an in-memory database.
    pub fn open(dir: Option<PathBuf>, limits: VectorLimits) -> Result<VectorDb> {
        let _ = (dir, limits);
        Err(VectorError::Unimplemented("VectorDb::open"))
    }

    pub fn limits(&self) -> &VectorLimits {
        &self.limits
    }

    pub fn dir(&self) -> Option<&PathBuf> {
        self.dir.as_ref()
    }

    pub fn create_collection(
        &mut self,
        _path: &CollectionPath,
        _spec: CollectionSpec,
    ) -> Result<()> {
        Err(VectorError::Unimplemented("create_collection"))
    }

    /// Drops the subtree; returns records removed.
    pub fn drop_collection(&mut self, _path: &CollectionPath) -> Result<u64> {
        Err(VectorError::Unimplemented("drop_collection"))
    }

    /// Sorted.
    pub fn collections(&self) -> Vec<CollectionPath> {
        Vec::new()
    }

    pub fn effective_spec(&self, _path: &CollectionPath) -> Result<EffectiveSpec> {
        Err(VectorError::Unimplemented("effective_spec"))
    }

    pub fn upsert(&mut self, _path: &CollectionPath, _body: RecordBody) -> Result<UpsertOutcome> {
        Err(VectorError::Unimplemented("upsert"))
    }

    pub fn remove(&mut self, _path: &CollectionPath, _key: &str) -> Result<Option<RecordId>> {
        Err(VectorError::Unimplemented("remove"))
    }

    pub fn get(&self, _path: &CollectionPath, _key: &str) -> Result<Option<RecordBody>> {
        Err(VectorError::Unimplemented("get"))
    }

    /// Pure read with bounded work.
    pub fn search(&self, _query: &Query) -> Result<Vec<Hit>> {
        Err(VectorError::Unimplemented("search"))
    }

    pub fn commitment(&self, _path: &CollectionPath) -> Result<Commitment> {
        Err(VectorError::Unimplemented("commitment"))
    }

    pub fn prove(&self, _path: &CollectionPath, _key: &str) -> Result<RecordProof> {
        Err(VectorError::Unimplemented("prove"))
    }

    /// Ascending `RecordId`, `limit <= 256`.
    pub fn export_records(
        &self,
        _path: &CollectionPath,
        _after: Option<RecordId>,
        _limit: usize,
    ) -> Result<Vec<RecordBody>> {
        Err(VectorError::Unimplemented("export_records"))
    }

    /// Validates every record; the caller's order decides which duplicate key wins.
    pub fn import_records(
        &mut self,
        _path: &CollectionPath,
        _records: Vec<RecordBody>,
    ) -> Result<ImportReport> {
        Err(VectorError::Unimplemented("import_records"))
    }

    pub fn compact(&mut self) -> Result<()> {
        Err(VectorError::Unimplemented("compact"))
    }

    pub fn stats(&self) -> DbStats {
        DbStats::default()
    }
}
