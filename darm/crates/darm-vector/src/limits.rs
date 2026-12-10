//! Hard bounds. Every field has a ceiling that configuration cannot exceed.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VectorLimits {
    pub max_dim: u32,
    pub max_spaces: usize,
    pub max_records_per_collection: usize,
    pub max_total_bytes: u64,
    pub max_record_bytes: usize,
    pub max_k: usize,
    pub max_oversample: u16,
    pub max_subtree_collections: usize,
}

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
        }
    }
}
