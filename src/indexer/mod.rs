pub mod chunker;
pub mod engine;
pub mod entity_extractor;
pub mod fts;
pub mod graph;
pub mod ollama;
pub mod qdrant;
pub mod search;
pub mod simhash;
pub mod text_extractor;

pub use chunker::Chunker;
pub use engine::{IndexEngine, IndexStats};
pub use fts::{FtsDocument, FtsIndex, FtsSearchResult, FtsStats};
pub use ollama::OllamaClient;
pub use qdrant::{CollectionStats, IndexedChunk, QdrantClient, SearchResult};
pub use search::{HybridSearchResult, HybridSearcher, SearchMode};
pub use simhash::{compute_simhash, hamming_distance};
pub use text_extractor::{ExtractedContent, TextExtractor};
