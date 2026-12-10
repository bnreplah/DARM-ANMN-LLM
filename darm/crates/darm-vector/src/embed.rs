//! Text embedder abstraction (the vector crate never embeds by itself).

pub trait TextEmbedder: Send + Sync {
    /// e.g. `"darm-hash/512"`; goes into `SpaceSpec::embedder`.
    fn embedder_id(&self) -> &str;
    fn dimensions(&self) -> usize;
    fn embed(&self, text: &str) -> Vec<f32>;
}
