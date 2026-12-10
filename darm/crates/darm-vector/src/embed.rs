//! Text embedder abstraction (the vector crate never embeds by itself).

///
/// SECURITY: implementations are untrusted code. Callers (see
/// `overlay::embed_checked`) cap the input text, and check the output length
/// and finiteness; an implementation must not block or panic.
pub trait TextEmbedder: Send + Sync {
    /// e.g. `"darm-hash/512"`; goes into `SpaceSpec::embedder`.
    fn embedder_id(&self) -> &str;
    /// Output length of `embed`.
    fn dimensions(&self) -> usize;
    /// Embed `text` into `dimensions()` floats.
    fn embed(&self, text: &str) -> Vec<f32>;
}
