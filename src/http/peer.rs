use crate::http::server::{SearchRequest, SearchResponse, SearchResultItem};
use crate::indexer::HybridSearchResult;
use std::time::Duration;
use tracing::{debug, warn};

const PEER_TIMEOUT: Duration = Duration::from_secs(10);

/// Client for querying peer Rhizome nodes.
pub struct PeerClient {
    client: reqwest::Client,
}

impl Default for PeerClient {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerClient {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(PEER_TIMEOUT)
            .build()
            .expect("Failed to create HTTP client");
        Self { client }
    }

    /// Search a single peer node. Returns results or empty vec on failure.
    pub async fn search(
        &self,
        peer_url: &str,
        query: &str,
        limit: usize,
        mode: &str,
    ) -> Vec<HybridSearchResult> {
        let url = format!("{}/api/search", peer_url.trim_end_matches('/'));

        let request = SearchRequest {
            query: query.to_string(),
            limit,
            mode: mode.to_string(),
        };

        debug!("Querying peer: {}", url);

        match self.client.post(&url).json(&request).send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    warn!("Peer {} returned status {}", peer_url, resp.status());
                    return Vec::new();
                }

                match resp.json::<SearchResponse>().await {
                    Ok(search_resp) => {
                        debug!(
                            "Peer {} ({}) returned {} results",
                            peer_url, search_resp.node, search_resp.count
                        );
                        search_resp
                            .results
                            .into_iter()
                            .enumerate()
                            .map(|(i, item)| to_hybrid_result(item, i))
                            .collect()
                    }
                    Err(e) => {
                        warn!("Failed to parse peer {} response: {}", peer_url, e);
                        Vec::new()
                    }
                }
            }
            Err(e) => {
                if e.is_timeout() {
                    warn!("Peer {} timed out", peer_url);
                } else {
                    warn!("Peer {} unreachable: {}", peer_url, e);
                }
                Vec::new()
            }
        }
    }

    /// Search multiple peers in parallel. Returns a vec of result sets.
    pub async fn search_peers(
        &self,
        peer_urls: &[String],
        query: &str,
        limit: usize,
        mode: &str,
    ) -> Vec<Vec<HybridSearchResult>> {
        let futures: Vec<_> = peer_urls
            .iter()
            .map(|url| self.search(url, query, limit, mode))
            .collect();

        futures::future::join_all(futures).await
    }
}

fn to_hybrid_result(item: SearchResultItem, rank: usize) -> HybridSearchResult {
    HybridSearchResult {
        url: item.url,
        title: item.title,
        snippet: item.snippet,
        score: item.score,
        vector_rank: Some(rank + 1),
        keyword_rank: None,
        graph_rank: None,
        quality_score: item.quality_score,
        content_simhash: 0,
    }
}
