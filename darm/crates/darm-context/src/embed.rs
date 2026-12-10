//! Adapter from `darm_memory::Embedder` to `darm_vector::TextEmbedder`.

use darm_vector::TextEmbedder;
use std::sync::Arc;

/// Adapter from a `darm_memory::Embedder`. The embedder is trusted code; its output is validated (finite, dimension) by `darm-vector` before use.
pub struct MemoryEmbedder {
    inner: Arc<dyn darm_memory::Embedder>,
    id: String,
}

impl MemoryEmbedder {
    pub fn new(inner: Arc<dyn darm_memory::Embedder>, id: impl Into<String>) -> Self {
        Self {
            inner,
            id: id.into(),
        }
    }
}

impl TextEmbedder for MemoryEmbedder {
    fn embedder_id(&self) -> &str {
        &self.id
    }

    fn dimensions(&self) -> usize {
        self.inner.dimensions()
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        self.inner.embed(text)
    }
}
