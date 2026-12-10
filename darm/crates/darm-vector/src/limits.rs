//! Hard bounds. Every field has a ceiling that configuration cannot exceed.

/// Configurable bounds. `VectorDb::open` clamps every field to
/// [`VectorLimits::HARD`] (and to at least 1), so configuration can lower a
/// bound but never lift it past the ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VectorLimits {
    /// Largest dense or multi dimension.
    pub max_dim: u32,
    /// Spaces per collection (inherited ones count).
    pub max_spaces: usize,
    /// Records per collection.
    pub max_records_per_collection: usize,
    /// Canonical bytes of all records in the database.
    pub max_total_bytes: u64,
    /// Canonical bytes of one record.
    pub max_record_bytes: usize,
    /// Largest `k` of a query.
    pub max_k: usize,
    /// Largest stage oversample factor.
    pub max_oversample: u16,
    /// Collections one subtree query may cover.
    pub max_subtree_collections: usize,
    /// Non-zero entries of one sparse vector (default 256, ceiling 512).
    pub max_sparse_nnz: usize,
    /// Token vectors of one multi-vector value (default 32, ceiling 64).
    pub max_multi_vecs: usize,
}

/// Collections per database (all depths). Fixed, not configurable.
pub const MAX_COLLECTIONS: usize = 4096;
/// Attribute pairs per record, and in the effective defaults of a collection.
pub const MAX_ATTRS: usize = 16;
/// Matryoshka levels per dense space.
pub const MAX_LEVELS: usize = 8;
/// Records accepted by one `import_records` call.
pub const MAX_IMPORT_BATCH: usize = 10_000;
/// Records returned by one `export_records` call.
pub const MAX_EXPORT_BATCH: usize = 256;
/// Candidates handed to multi-vector rescoring.
pub const MAX_RESCORE_CANDIDATES: usize = 1000;
/// Multiply-add budget for one search; a query that would exceed it is
/// refused before it scans anything.
pub const MAX_SEARCH_OPS: u64 = 4_000_000_000;

impl Default for VectorLimits {
    fn default() -> Self {
        Self {
            max_dim: 1024,
            max_spaces: 4,
            max_records_per_collection: 100_000,
            max_total_bytes: 256 * 1024 * 1024,
            max_record_bytes: 64 * 1024,
            max_k: 20,
            max_oversample: 4,
            max_subtree_collections: 64,
            max_sparse_nnz: 256,
            max_multi_vecs: 32,
        }
    }
}

impl VectorLimits {
    /// Ceilings from architecture table A.6.
    pub const HARD: VectorLimits = VectorLimits {
        max_dim: 4096,
        max_spaces: 8,
        max_records_per_collection: 1_000_000,
        max_total_bytes: 4 * 1024 * 1024 * 1024,
        max_record_bytes: 256 * 1024,
        max_k: 100,
        max_oversample: 16,
        max_subtree_collections: 256,
        max_sparse_nnz: 512,
        max_multi_vecs: 64,
    };

    /// Clamp every field to its hard ceiling (and to at least 1).
    #[must_use]
    pub fn clamped(self) -> VectorLimits {
        let hard = Self::HARD;
        VectorLimits {
            max_dim: self.max_dim.clamp(1, hard.max_dim),
            max_spaces: self.max_spaces.clamp(1, hard.max_spaces),
            max_records_per_collection: self
                .max_records_per_collection
                .clamp(1, hard.max_records_per_collection),
            max_total_bytes: self.max_total_bytes.clamp(1, hard.max_total_bytes),
            max_record_bytes: self.max_record_bytes.clamp(1, hard.max_record_bytes),
            max_k: self.max_k.clamp(1, hard.max_k),
            max_oversample: self.max_oversample.clamp(1, hard.max_oversample),
            max_subtree_collections: self
                .max_subtree_collections
                .clamp(1, hard.max_subtree_collections),
            max_sparse_nnz: self.max_sparse_nnz.clamp(1, hard.max_sparse_nnz),
            max_multi_vecs: self.max_multi_vecs.clamp(1, hard.max_multi_vecs),
        }
    }
}
