//! Adapter from `darm_memory::Embedder` to `darm_vector::TextEmbedder`.

use darm_vector::TextEmbedder;
use std::sync::Arc;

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
