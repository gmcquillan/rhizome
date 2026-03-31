use crate::config::IndexConfig;
use crate::crawler::link_extractor::{DomainScope, LinkExtractor};
use crate::crawler::ContentStorage;
use crate::indexer::chunker::Chunker;
use crate::indexer::fts::{FtsDocument, FtsIndex};
use crate::indexer::entity_extractor;
use crate::indexer::graph;
use crate::indexer::ollama::OllamaClient;
use crate::indexer::qdrant::{IndexedChunk, QdrantClient};
use crate::indexer::search::{HybridSearchResult, HybridSearcher, SearchMode};
use crate::indexer::simhash::compute_simhash;
use crate::indexer::text_extractor::TextExtractor;
use anyhow::{anyhow, Result};
use rusqlite::Connection;
use std::path::Path;
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Check if a URL should be indexed based on known junk patterns.
/// Returns false for user profiles, settings, login pages, etc.
///
/// Note: `TextExtractor::url_quality_penalty` also penalizes some URL patterns
/// (pagination, tags, sort orders) that ARE worth indexing but at reduced quality.
/// This function blocks URLs that should never be indexed at all.
fn should_index_url(url: &str) -> bool {
    let skip_patterns = [
        "/user?id=",
        "/settings",
        "/login",
        "/register",
        "/submit",
        "/forgot",
        "/flag",
        "/reply",
    ];

    for pattern in &skip_patterns {
        if url.contains(pattern) {
            return false;
        }
    }

    true
}

pub struct IndexEngine {
    #[allow(dead_code)]
    config: IndexConfig,
    ollama: OllamaClient,
    qdrant: QdrantClient,
    fts: FtsIndex,
    storage: ContentStorage,
    text_extractor: TextExtractor,
    chunker: Chunker,
    link_extractor: LinkExtractor,
}

#[derive(Debug, Clone)]
pub struct IndexStats {
    pub pages_indexed: usize,
    pub chunks_created: usize,
    pub fts_documents: usize,
    pub vector_points: u64,
}

impl IndexEngine {
    pub async fn new(
        config: IndexConfig,
        index_db_path: &Path,
        raw_storage_path: &Path,
    ) -> Result<Self> {
        // Initialize Ollama client
        let ollama = OllamaClient::new(&config.ollama_url, &config.embedding_model);

        // Check Ollama health
        if !ollama.check_health().await? {
            return Err(anyhow!(
                "Cannot connect to Ollama at {}. Is it running?",
                config.ollama_url
            ));
        }

        // Check if model is available
        if !ollama.check_model_available().await? {
            return Err(anyhow!(
                "Model '{}' not found in Ollama. Run: ollama pull {}",
                config.embedding_model,
                config.embedding_model
            ));
        }

        // Initialize Qdrant client
        let qdrant = QdrantClient::new(&config.qdrant_url).await?;

        // Check Qdrant health
        if !qdrant.check_health().await? {
            return Err(anyhow!(
                "Cannot connect to Qdrant at {}. Is it running?",
                config.qdrant_url
            ));
        }

        // Ensure collection exists
        qdrant.ensure_collection().await?;

        // Initialize FTS index
        if let Some(parent) = index_db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(index_db_path)?;
        let fts = FtsIndex::new(conn)?;

        // Initialize content storage (read-only for indexer)
        let storage = ContentStorage::new(raw_storage_path)?;

        Ok(Self {
            config,
            ollama,
            qdrant,
            fts,
            storage,
            text_extractor: TextExtractor::new(),
            chunker: Chunker::default(),
            link_extractor: LinkExtractor::new(DomainScope::Any, &[]),
        })
    }

    pub async fn index_all(&self, crawl_db_path: &Path) -> Result<IndexStats> {
        let crawl_conn = Connection::open(crawl_db_path)?;

        // Get all completed URLs with their content hashes
        let mut stmt = crawl_conn.prepare(
            "SELECT url, content_hash FROM urls WHERE status = 'completed' AND content_hash IS NOT NULL",
        )?;

        let urls: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .filter_map(|r| r.ok())
            .collect();

        info!("Found {} completed pages to index", urls.len());

        let mut stats = IndexStats {
            pages_indexed: 0,
            chunks_created: 0,
            fts_documents: 0,
            vector_points: 0,
        };

        for (url, content_hash) in urls {
            match self.index_page(&url, &content_hash).await {
                Ok(page_stats) => {
                    stats.pages_indexed += 1;
                    stats.chunks_created += page_stats.chunks;
                    stats.fts_documents += 1;
                    info!("Indexed: {} ({} chunks)", url, page_stats.chunks);
                }
                Err(e) => {
                    warn!("Failed to index {}: {}", url, e);
                }
            }
        }

        // Get final vector count
        stats.vector_points = self.qdrant.get_stats().await?.points_count;

        Ok(stats)
    }

    async fn index_page(&self, url: &str, content_hash: &str) -> Result<PageIndexStats> {
        // Check if already indexed with same content
        if self.fts.is_indexed(content_hash)? {
            debug!("Already indexed (unchanged): {}", url);
            return Ok(PageIndexStats { chunks: 0 });
        }

        // Skip URLs that match junk patterns
        if !should_index_url(url) {
            debug!("Skipping junk URL: {}", url);
            return Ok(PageIndexStats { chunks: 0 });
        }

        // Clean up old data for this URL before re-indexing
        if let Err(e) = self.qdrant.delete_by_url(url).await {
            warn!("Failed to delete old Qdrant chunks for {}: {}", url, e);
        }
        if let Err(e) = self.fts.delete_document(url) {
            warn!("Failed to delete old FTS document for {}: {}", url, e);
        }

        // Read raw HTML
        let html = self.storage.read(content_hash)?;

        // Extract structured links for the link graph
        let structured_links = self.link_extractor.extract_links_with_anchors(&html, url);

        // Extract text content
        let extracted = self.text_extractor.extract(&html, url);

        let content_simhash = compute_simhash(&extracted.content);

        if extracted.content.is_empty() {
            debug!("No content extracted from {}", url);
            return Ok(PageIndexStats { chunks: 0 });
        }

        let page_id = Uuid::new_v4();

        // Index in FTS
        let fts_doc = FtsDocument {
            page_id,
            url: url.to_string(),
            title: extracted.title.clone(),
            description: extracted.description.clone().unwrap_or_default(),
            content: extracted.content.clone(),
            quality_score: extracted.quality_score,
            heading_count: extracted.headings.len(),
            content_simhash,
        };
        self.fts.index_document(&fts_doc, content_hash)?;

        // Store link edges in the link graph
        if let Err(e) = graph::store_link_edges(
            self.fts.conn(),
            page_id,
            &structured_links,
        ) {
            warn!("Failed to store link edges for {}: {}", url, e);
        }

        // Extract and store entities (graph layer 2)
        let entities = entity_extractor::extract_entities_heuristic(
            &extracted.title,
            &extracted.headings,
            &extracted.content,
        );
        if !entities.is_empty() {
            if let Err(e) = entity_extractor::store_page_entities(
                self.fts.conn(),
                &page_id.to_string(),
                &entities,
            ) {
                warn!("Failed to store entities for {}: {}", url, e);
            }
        }

        // Prepend description to content before chunking so it enters chunk #0
        let content_for_chunking = match extracted.description {
            Some(ref desc) if !desc.is_empty() => format!("{}\n\n{}", desc, extracted.content),
            _ => extracted.content.clone(),
        };

        // Chunk content for vector embedding
        let chunks = self.chunker.chunk(&content_for_chunking);

        if chunks.is_empty() {
            return Ok(PageIndexStats { chunks: 0 });
        }

        // Create indexed chunks
        let indexed_chunks: Vec<IndexedChunk> = chunks
            .iter()
            .map(|chunk| IndexedChunk {
                id: Uuid::new_v4().to_string(),
                url: url.to_string(),
                title: extracted.title.clone(),
                chunk_text: chunk.text.clone(),
                chunk_index: chunk.index,
                page_id,
                quality_score: extracted.quality_score,
                content_simhash,
            })
            .collect();

        // Generate embeddings
        let texts: Vec<String> = chunks.iter().map(|c| c.text.clone()).collect();
        let embeddings = self.ollama.embed_documents_batch(&texts).await?;

        // Store in Qdrant
        self.qdrant
            .upsert_chunks(&indexed_chunks, &embeddings)
            .await?;

        Ok(PageIndexStats {
            chunks: chunks.len(),
        })
    }

    /// Compute PageRank over the link graph.
    pub fn compute_pagerank(&self) -> Result<usize> {
        crate::indexer::graph::compute_pagerank(self.fts.conn(), 0.85, 100)
    }

    /// Reinforce similarity edges based on search results.
    /// Call this after search to strengthen co-occurring result pairs.
    pub fn reinforce_search_results(&self, result_urls: &[String]) -> Result<usize> {
        // For each pair of result URLs, find matching similarity edges and boost them
        let conn = self.fts.conn();
        let mut reinforced = 0;
        // This is a simplified version since we don't have local chunk IDs easily.
        // For now, this is a no-op placeholder until the vec_store migration provides local chunk IDs.
        let _ = (conn, result_urls, &mut reinforced);
        Ok(0)
    }

    /// Build the similarity graph from vector embeddings.
    /// Queries Qdrant for k-NN neighbors and stores edges in SQLite.
    pub async fn build_similarity_graph(&self) -> Result<usize> {
        // This requires iterating all vectors in Qdrant and finding k-NN for each.
        // Current Qdrant client doesn't expose scroll/iterate operations.
        // Placeholder until vec_store migration provides local embeddings.
        info!("Similarity graph build: skipped (requires local vector store)");
        Ok(0)
    }

    /// Apply memory decay to similarity interaction boosts.
    pub fn decay_similarity_boosts(&self) -> Result<usize> {
        crate::indexer::graph::decay_interaction_boosts(self.fts.conn(), 0.95)
    }

    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        mode: SearchMode,
    ) -> Result<Vec<HybridSearchResult>> {
        let searcher = HybridSearcher::new(&self.ollama, &self.qdrant, &self.fts)
            .with_graph_config(self.config.graph.clone());
        let results = searcher.search(query, limit, mode).await?;

        // Post-search reinforcement (non-blocking, best-effort)
        if results.len() >= 2 {
            let result_urls: Vec<String> = results.iter().map(|r| r.url.clone()).collect();
            if let Err(e) = self.reinforce_search_results(&result_urls) {
                debug!("Similarity reinforcement skipped: {}", e);
            }
        }

        Ok(results)
    }

    pub fn get_fts_stats(&self) -> Result<crate::indexer::fts::FtsStats> {
        self.fts.get_stats()
    }

    /// Delete a URL from the FTS index.
    pub fn delete_url(&self, url: &str) -> Result<bool> {
        self.fts.delete_document(url)
    }

    /// Delete a URL's vector chunks from Qdrant.
    pub async fn delete_url_vectors(&self, url: &str) -> Result<()> {
        self.qdrant.delete_by_url(url).await
    }

    /// Delete all FTS documents matching a domain.
    pub fn delete_domain(&self, domain: &str) -> Result<usize> {
        self.fts.delete_by_domain(domain)
    }

    /// Delete all vector points matching a domain.
    pub async fn delete_domain_vectors(&self, domain: &str) -> Result<()> {
        self.qdrant.delete_by_domain(domain).await
    }

    /// Delete all FTS documents.
    pub fn delete_all_fts(&self) -> Result<usize> {
        self.fts.delete_all()
    }

    /// Delete all vector points.
    pub async fn delete_all_vectors(&self) -> Result<()> {
        self.qdrant.delete_all_points().await
    }

    pub async fn get_vector_stats(&self) -> Result<crate::indexer::qdrant::CollectionStats> {
        self.qdrant.get_stats().await
    }

    /// Get a reference to the FTS index connection for direct graph queries.
    pub fn fts_conn(&self) -> &rusqlite::Connection {
        self.fts.conn()
    }
}

#[derive(Debug)]
struct PageIndexStats {
    chunks: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_index_url() {
        assert!(should_index_url("https://example.com/blog/article"));
        assert!(should_index_url("https://tildes.net/~science"));
        assert!(should_index_url("https://news.ycombinator.com/item?id=12345"));

        assert!(!should_index_url("https://news.ycombinator.com/user?id=someone"));
        assert!(!should_index_url("https://tildes.net/settings/filters"));
        assert!(!should_index_url("https://example.com/login"));
        assert!(!should_index_url("https://news.ycombinator.com/submit"));
    }

    #[test]
    fn test_index_stats() {
        let stats = IndexStats {
            pages_indexed: 10,
            chunks_created: 50,
            fts_documents: 10,
            vector_points: 50,
        };

        assert_eq!(stats.pages_indexed, 10);
        assert_eq!(stats.chunks_created, 50);
    }
}
