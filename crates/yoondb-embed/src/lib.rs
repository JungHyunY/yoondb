#[cfg(feature = "local")]
pub mod local;
pub mod provider;
pub mod sync;

#[cfg(feature = "local")]
pub use local::{install_model, LocalEmbedder};
pub use provider::{
    EmbedError, EmbedResult, EmbeddingProvider, OllamaEmbedder, OpenAiCompatEmbedder,
};
pub use sync::{
    compile_context_lock_free, query_with_text, query_with_text_lock_free,
    sync_pending_embeddings_in_process, sync_pending_embeddings_lock_free, HybridQueryResponse,
    SyncReport,
};