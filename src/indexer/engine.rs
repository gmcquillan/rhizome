use crate::config::IndexConfig;
use crate::crawler::frontier::normalize_url;
use crate::crawler::link_extractor::{DomainScope, LinkExtractor};
use crate::crawler::ContentStorage;
use crate::indexer::chunker::Chunker;
use crate::indexer::fts::{FtsDocument, FtsIndex};
use crate::indexer::entity_extractor;
use crate::indexer::graph;
use crate::indexer::ollama::OllamaClient;
use url::Url;
use crate::indexer::vec_store::{IndexedChunk, VecStore, VecStoreStats};
use crate::indexer::search::{HybridSearchResult, HybridSearcher, SearchMode};
use crate::indexer::simhash::compute_simhash;
use crate::indexer::text_extractor::TextExtractor;
use anyhow::{anyhow, Result};
use rusqlite::Connection;
use rusqlite::ffi::sqlite3_auto_extension;
use sqlite_vec::sqlite3_vec_init;
use std::path::Path;
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Check if a URL should be indexed based on known junk patterns.
/// Returns false for user profiles, settings, login pages, search results, etc.
///
/// Note: `TextExtractor::url_quality_penalty` also penalizes some URL patterns
/// (pagination, tags, sort orders) that ARE worth indexing but at reduced quality.
/// This function blocks URLs that should never be indexed at all.
fn should_index_url(url: &str) -> bool {
    let parsed = match Url::parse(url) {
        Ok(u) => u,
        Err(_) => return true, // don't block unparseable URLs silently
    };

    let path = parsed.path().to_lowercase();
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    // Path segments that indicate non-content pages at any position
    let non_content_segments = [
        "login", "logout", "signin", "sign-in", "signup", "sign-up",
        "register", "forgot", "reset-password",
        "settings", "preferences", "account",
        "submit", "flag", "reply", "vote", "upvote", "downvote", "report",
        "wp-admin", "admin", "cgi-bin",
        "feed", "rss", "atom",
        "print",
    ];
    if segments.iter().any(|s| non_content_segments.contains(s)) {
        return false;
    }

    // Query parameters that indicate non-content pages
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (k.to_lowercase(), v.to_lowercase()))
        .collect();

    // Exact key=value matches
    let blocked_pairs = [("action", "edit"), ("action", "login")];
    if pairs.iter().any(|(k, v)| blocked_pairs.iter().any(|(bk, bv)| k == bk && v == bv)) {
        return false;
    }

    // Keys whose mere presence indicates non-content
    let blocked_keys = ["returnto", "redirect", "startid"];
    if pairs.iter().any(|(k, _)| blocked_keys.contains(&k.as_str())) {
        return false;
    }

    // Keys that contain non-content markers
    if pairs.iter().any(|(k, v)| k == "tt" && v.starts_with("voteresults")) {
        return false;
    }

    // Search result pages: search-query params with a non-empty value
    let search_keys = ["q", "query", "search"];
    if pairs.iter().any(|(k, v)| search_keys.contains(&k.as_str()) && !v.is_empty()) {
        return false;
    }

    // User profile pages (e.g. /user?id=someone)
    if segments.first() == Some(&"user") && pairs.iter().any(|(k, _)| k == "id") {
        return false;
    }

    true
}

/// Register sqlite-vec extension. Safe to call multiple times.
pub fn register_sqlite_vec() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        unsafe {
            sqlite3_auto_extension(Some(std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(
                    *mut rusqlite::ffi::sqlite3,
                    *mut *mut i8,
                    *const rusqlite::ffi::sqlite3_api_routines,
                ) -> i32,
            >(sqlite3_vec_init as *const ())));
        }
    });
}

pub struct IndexEngine {
    #[allow(dead_code)]
    config: IndexConfig,
    ollama: OllamaClient,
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
    pub pages_embedded: usize,
    pub skipped_heuristic: usize,
    pub skipped_dross: usize,
    pub fts_only_discussion: usize,
    pub fts_only_data: usize,
}

struct PageIndexResult {
    chunks: usize,
    tier: IndexTier,
}

#[derive(Debug)]
enum IndexTier {
    Embedded,          // FTS + vector embedding
    FtsOnly,           // FTS only (discussion/data)
    SkippedHeuristic,  // Below quality threshold
    SkippedDross,      // LLM classified as dross
    SkippedJunk,       // URL pattern match
    Unchanged,         // Already indexed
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

        // Register sqlite-vec extension before opening any connections
        register_sqlite_vec();

        // Initialize FTS index (also opens the shared DB connection)
        if let Some(parent) = index_db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(index_db_path)?;
        let bm25_weights = [
            config.bm25_weight_url,
            config.bm25_weight_title,
            config.bm25_weight_description,
            config.bm25_weight_content,
        ];
        let fts = FtsIndex::with_bm25_weights(conn, bm25_weights)?;

        // Initialize VecStore on the same connection (validates schema)
        let _vec_store = VecStore::new(fts.conn())?;

        // Initialize content storage (read-only for indexer)
        let storage = ContentStorage::new(raw_storage_path)?;

        Ok(Self {
            config,
            ollama,
            fts,
            storage,
            text_extractor: TextExtractor::new(),
            chunker: Chunker::default(),
            link_extractor: LinkExtractor::new(DomainScope::Any, &[]),
        })
    }

    /// Get a VecStore reference backed by the shared connection.
    fn vec_store(&self) -> Result<VecStore<'_>> {
        VecStore::new(self.fts.conn())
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

        let total_pages = urls.len();
        info!("Found {} completed pages to index", total_pages);

        let mut stats = IndexStats {
            pages_indexed: 0,
            chunks_created: 0,
            fts_documents: 0,
            vector_points: 0,
            pages_embedded: 0,
            skipped_heuristic: 0,
            skipped_dross: 0,
            fts_only_discussion: 0,
            fts_only_data: 0,
        };

        // Check triage model availability once
        if self.config.enable_triage
            && !self
                .ollama
                .is_model_available(&self.config.triage_model)
                .await
                .unwrap_or(false)
        {
            warn!(
                "Triage model '{}' not available. Run: ollama pull {}",
                self.config.triage_model, self.config.triage_model
            );
            warn!("Falling back to heuristic-only filtering");
        }

        let start_time = std::time::Instant::now();
        let mut last_progress = std::time::Instant::now();

        for (url, content_hash) in urls {
            match self.index_page(&url, &content_hash).await {
                Ok(result) => {
                    stats.pages_indexed += 1;
                    stats.chunks_created += result.chunks;
                    match &result.tier {
                        IndexTier::Embedded => {
                            stats.pages_embedded += 1;
                            stats.fts_documents += 1;
                        }
                        IndexTier::FtsOnly => {
                            stats.fts_documents += 1;
                        }
                        IndexTier::SkippedHeuristic => stats.skipped_heuristic += 1,
                        IndexTier::SkippedDross => stats.skipped_dross += 1,
                        IndexTier::SkippedJunk | IndexTier::Unchanged => {}
                    }
                    info!("Indexed: {} ({} chunks)", url, result.chunks);
                }
                Err(e) => {
                    warn!("Failed to index {}: {}", url, e);
                }
            }

            // Progress report every 30 seconds
            if last_progress.elapsed().as_secs() >= 30 {
                let elapsed = start_time.elapsed().as_secs_f64();
                let rate = stats.pages_indexed as f64 / elapsed;
                let remaining = if rate > 0.0 {
                    (total_pages - stats.pages_indexed) as f64 / rate
                } else {
                    0.0
                };
                info!(
                    "Progress: {}/{} pages ({:.0}%) | {:.1} pages/s | embedded: {} | FTS: {} | skipped: {} | ETA: {:.0}s",
                    stats.pages_indexed,
                    total_pages,
                    stats.pages_indexed as f64 / total_pages as f64 * 100.0,
                    rate,
                    stats.pages_embedded,
                    stats.fts_documents,
                    stats.skipped_heuristic + stats.skipped_dross,
                    remaining
                );
                last_progress = std::time::Instant::now();
            }
        }

        // Get final vector count
        stats.vector_points = self.vec_store()?.get_stats()?.chunk_count;

        Ok(stats)
    }

    async fn index_page(&self, url: &str, content_hash: &str) -> Result<PageIndexResult> {
        // Normalize URL to canonical form (https, no www, sorted params)
        let url = if let Ok(parsed) = Url::parse(url) {
            normalize_url(&parsed)
        } else {
            url.to_string()
        };
        let url = url.as_str();

        // Check if already indexed with same content
        if self.fts.is_indexed(content_hash)? {
            debug!("Already indexed (unchanged): {}", url);
            return Ok(PageIndexResult {
                chunks: 0,
                tier: IndexTier::Unchanged,
            });
        }

        // Skip URLs that match junk patterns
        if !should_index_url(url) {
            debug!("Skipping junk URL: {}", url);
            return Ok(PageIndexResult {
                chunks: 0,
                tier: IndexTier::SkippedJunk,
            });
        }

        // Clean up old data for this URL before re-indexing
        let vec_store = self.vec_store()?;
        if let Err(e) = vec_store.delete_by_url(url) {
            warn!("Failed to delete old vector chunks for {}: {}", url, e);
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
            return Ok(PageIndexResult {
                chunks: 0,
                tier: IndexTier::SkippedHeuristic,
            });
        }

        // Stage A: Heuristic filter — skip entirely (no FTS, no embed)
        if extracted.quality_score < self.config.min_quality_for_embedding
            || extracted.content.len() < self.config.min_content_length_for_embedding
        {
            debug!(
                "Skipping (heuristic): {} (quality={:.2}, len={})",
                url,
                extracted.quality_score,
                extracted.content.len()
            );
            return Ok(PageIndexResult {
                chunks: 0,
                tier: IndexTier::SkippedHeuristic,
            });
        }

        // Stage B: LLM triage — determines tier
        let content_class = if self.config.enable_triage {
            let preview_end = {
                let target = extracted.content.len().min(500);
                let mut end = target;
                while end > 0 && !extracted.content.is_char_boundary(end) {
                    end -= 1;
                }
                end
            };
            let content_preview = &extracted.content[..preview_end];
            match self
                .ollama
                .classify_content(
                    &self.config.triage_model,
                    &extracted.title,
                    content_preview,
                )
                .await
            {
                Ok(class) => Some(class),
                Err(e) => {
                    debug!("Triage failed for {}, defaulting to FTS+embed: {}", url, e);
                    None
                }
            }
        } else {
            None // No triage — embed everything
        };

        // Apply 3-tier decision
        use crate::indexer::ollama::ContentClass;
        match content_class {
            Some(ContentClass::Dross) => {
                debug!("Skipping (dross): {}", url);
                return Ok(PageIndexResult {
                    chunks: 0,
                    tier: IndexTier::SkippedDross,
                });
            }
            Some(ContentClass::Discussion) | Some(ContentClass::Data) => {
                // FTS only — index for keyword search but skip expensive embedding
                let page_id = Uuid::new_v4();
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
                debug!("FTS only ({:?}): {}", content_class.unwrap(), url);
                return Ok(PageIndexResult {
                    chunks: 0,
                    tier: IndexTier::FtsOnly,
                });
            }
            Some(ContentClass::Informative) | None => {
                // Fall through to full FTS + embed pipeline
            }
        }

        // === Full pipeline: FTS + embedding ===
        let page_id = Uuid::new_v4();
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

        let mut chunks = self.chunker.chunk(&content_for_chunking);

        // Cap chunks to limit embedding cost on very long pages
        if chunks.len() > self.config.max_chunks_per_page {
            debug!(
                "Capping chunks from {} to {} for {}",
                chunks.len(),
                self.config.max_chunks_per_page,
                url
            );
            chunks.truncate(self.config.max_chunks_per_page);
        }

        if chunks.is_empty() {
            return Ok(PageIndexResult {
                chunks: 0,
                tier: IndexTier::FtsOnly,
            });
        }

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

        let texts: Vec<String> = chunks.iter().map(|c| c.text.clone()).collect();
        let embeddings = self.ollama.embed_documents_batch(&texts).await?;

        vec_store.upsert_chunks(&indexed_chunks, &embeddings)?;

        Ok(PageIndexResult {
            chunks: chunks.len(),
            tier: IndexTier::Embedded,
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
        let vec_store = self.vec_store()?;
        let searcher = HybridSearcher::new(&self.ollama, &vec_store, &self.fts)
            .with_graph_config(self.config.graph.clone())
            .with_fts_or_fallback_threshold(self.config.fts_or_fallback_threshold);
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

    /// Search across local index and remote indexes, fusing results via RRF.
    pub async fn search_with_remotes(
        &self,
        query: &str,
        limit: usize,
        mode: SearchMode,
        remote_paths: &[std::path::PathBuf],
        remote_embedding_models: &[String],
    ) -> Result<Vec<HybridSearchResult>> {
        use crate::indexer::fts::FtsIndex;

        // Fetch more from each source for better fusion
        let per_source_limit = (limit * 3).max(30);

        // Local search
        let local_results = self.search(query, per_source_limit, mode).await?;
        debug!("Local search returned {} results", local_results.len());

        if remote_paths.is_empty() {
            return Ok(local_results.into_iter().take(limit).collect());
        }

        // Query embedding is computed lazily by HybridSearcher when needed

        // Search each remote
        let mut all_result_sets: Vec<Vec<HybridSearchResult>> = vec![local_results];

        for (i, remote_path) in remote_paths.iter().enumerate() {
            if !remote_path.exists() {
                warn!("Remote index not found: {}", remote_path.display());
                continue;
            }

            let conn = match Connection::open_with_flags(
                remote_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) {
                Ok(c) => c,
                Err(e) => {
                    warn!("Failed to open remote {}: {}", remote_path.display(), e);
                    continue;
                }
            };

            let fts = match FtsIndex::open_readonly(conn) {
                Ok(f) => f,
                Err(e) => {
                    warn!("Failed to open remote FTS {}: {}", remote_path.display(), e);
                    continue;
                }
            };

            // Determine if semantic search is possible for this remote
            let model_matches = remote_embedding_models
                .get(i)
                .map(|m| m == &self.config.embedding_model)
                .unwrap_or(false);

            let effective_mode = if !model_matches && mode != SearchMode::Keyword {
                debug!(
                    "Remote {} uses different embedding model, falling back to keyword",
                    remote_path.display()
                );
                SearchMode::Keyword
            } else {
                mode
            };

            let remote_results = match effective_mode {
                SearchMode::Keyword => {
                    // Keyword-only search on the remote
                    match fts.search(query, per_source_limit) {
                        Ok(results) => results
                            .into_iter()
                            .enumerate()
                            .map(|(rank, r)| HybridSearchResult {
                                url: r.url,
                                title: r.title,
                                snippet: r.snippet,
                                score: -r.rank,
                                vector_rank: None,
                                keyword_rank: Some(rank + 1),
                                graph_rank: None,
                                quality_score: r.quality_score,
                                content_simhash: r.content_simhash,
                            })
                            .collect(),
                        Err(e) => {
                            warn!("Remote keyword search failed: {}", e);
                            Vec::new()
                        }
                    }
                }
                _ => {
                    // Hybrid or semantic — need vec_store too
                    let vec_store = match VecStore::new(fts.conn()) {
                        Ok(v) => v,
                        Err(e) => {
                            warn!("Failed to open remote vec_store: {}", e);
                            // Fall back to keyword
                            match fts.search(query, per_source_limit) {
                                Ok(results) => {
                                    let converted: Vec<HybridSearchResult> = results
                                        .into_iter()
                                        .enumerate()
                                        .map(|(rank, r)| HybridSearchResult {
                                            url: r.url,
                                            title: r.title,
                                            snippet: r.snippet,
                                            score: -r.rank,
                                            vector_rank: None,
                                            keyword_rank: Some(rank + 1),
                                            graph_rank: None,
                                            quality_score: r.quality_score,
                                            content_simhash: r.content_simhash,
                                        })
                                        .collect();
                                    all_result_sets.push(converted);
                                    continue;
                                }
                                Err(_) => continue,
                            }
                        }
                    };

                    let searcher = HybridSearcher::new(&self.ollama, &vec_store, &fts);
                    match searcher.search(query, per_source_limit, effective_mode).await {
                        Ok(r) => r,
                        Err(e) => {
                            warn!("Remote hybrid search failed: {}", e);
                            Vec::new()
                        }
                    }
                }
            };

            debug!(
                "Remote {} returned {} results",
                remote_path.display(),
                remote_results.len()
            );
            all_result_sets.push(remote_results);
        }

        // Fuse all result sets via RRF
        Ok(fuse_multi_source_results(all_result_sets, limit))
    }

    pub fn get_fts_stats(&self) -> Result<crate::indexer::fts::FtsStats> {
        self.fts.get_stats()
    }

    pub fn get_vec_stats(&self) -> Result<VecStoreStats> {
        self.vec_store()?.get_stats()
    }

    /// Delete a URL from the FTS index.
    pub fn delete_url(&self, url: &str) -> Result<bool> {
        self.fts.delete_document(url)
    }

    /// Delete a URL's vector chunks.
    pub fn delete_url_vectors(&self, url: &str) -> Result<()> {
        self.vec_store()?.delete_by_url(url)
    }

    /// Delete all FTS documents matching a domain.
    pub fn delete_domain(&self, domain: &str) -> Result<usize> {
        self.fts.delete_by_domain(domain)
    }

    /// Delete all vector points matching a domain.
    pub fn delete_domain_vectors(&self, domain: &str) -> Result<()> {
        self.vec_store()?.delete_by_domain(domain)
    }

    /// Delete all FTS documents.
    pub fn delete_all_fts(&self) -> Result<usize> {
        self.fts.delete_all()
    }

    /// Delete all vector points.
    pub fn delete_all_vectors(&self) -> Result<()> {
        self.vec_store()?.delete_all()
    }

    /// Get a reference to the FTS index connection for direct graph queries.
    pub fn fts_conn(&self) -> &rusqlite::Connection {
        self.fts.conn()
    }
}

/// Fuse results from multiple sources using Reciprocal Rank Fusion.
/// Each source's results are treated as a separate ranked list.
/// Deduplicates by URL (keeps highest-scoring version).
pub fn fuse_multi_source_results(
    result_sets: Vec<Vec<HybridSearchResult>>,
    limit: usize,
) -> Vec<HybridSearchResult> {
    use std::collections::HashMap;

    const RRF_K: f64 = 60.0;

    let mut url_scores: HashMap<String, (f64, HybridSearchResult)> = HashMap::new();

    for results in &result_sets {
        for (rank, result) in results.iter().enumerate() {
            let rrf_score = 1.0 / (RRF_K + (rank + 1) as f64);

            url_scores
                .entry(result.url.clone())
                .and_modify(|(score, existing)| {
                    *score += rrf_score;
                    // Keep the version with better quality score
                    if result.quality_score > existing.quality_score {
                        *existing = result.clone();
                    }
                })
                .or_insert((rrf_score, result.clone()));
        }
    }

    let mut fused: Vec<(f64, HybridSearchResult)> = url_scores.into_values().collect();
    fused.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());

    fused
        .into_iter()
        .take(limit)
        .map(|(score, mut result)| {
            result.score = score;
            result
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_index_url() {
        // Content pages — should be indexed
        assert!(should_index_url("https://example.com/blog/article"));
        assert!(should_index_url("https://tildes.net/~science"));
        assert!(should_index_url("https://news.ycombinator.com/item?id=12345"));
        assert!(should_index_url("https://example.com/2024/great-article"));

        // Auth/account pages — never index
        assert!(!should_index_url("https://example.com/login"));
        assert!(!should_index_url("https://example.com/Login")); // case insensitive
        assert!(!should_index_url("https://example.com/SETTINGS/profile"));
        assert!(!should_index_url("https://news.ycombinator.com/submit"));
        assert!(!should_index_url("https://tildes.net/settings/filters"));

        // User profiles
        assert!(!should_index_url("https://news.ycombinator.com/user?id=someone"));

        // Search result pages
        assert!(!should_index_url("https://example.com/search?q=hello"));
        assert!(!should_index_url("https://example.com/results?query=test"));

        // Admin/CMS
        assert!(!should_index_url("https://example.com/wp-admin/post.php"));
        assert!(!should_index_url("https://example.com/admin/dashboard"));

        // Feed endpoints
        assert!(!should_index_url("https://example.com/feed"));
        assert!(!should_index_url("https://example.com/blog/rss"));
        assert!(!should_index_url("https://example.com/atom"));

        // Print pages
        assert!(!should_index_url("https://example.com/article/print"));

        // Query-param junk
        assert!(!should_index_url("https://wiki.example.com/page?action=edit"));
    }

    #[test]
    fn test_index_stats() {
        let stats = IndexStats {
            pages_indexed: 10,
            chunks_created: 50,
            fts_documents: 10,
            vector_points: 50,
            pages_embedded: 5,
            skipped_heuristic: 2,
            skipped_dross: 1,
            fts_only_discussion: 1,
            fts_only_data: 1,
        };

        assert_eq!(stats.pages_indexed, 10);
        assert_eq!(stats.chunks_created, 50);
    }
}
