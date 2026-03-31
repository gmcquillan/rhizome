use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hypha::capability::{CapabilityToken, InviteConfig};
use hypha::node::{NodeConfig, Peer};
use hypha::HyphaNode;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use crate::config::Config;
use crate::http::server::{
    EngineHandle, SearchRequest, SearchResponse, SearchResultItem,
};
use crate::indexer::{HybridSearchResult, SearchMode};

/// Bridge between Rhizome and the Hypha P2P protocol.
/// Owns the HyphaNode and manages peer connections.
pub struct HyphaBridge {
    node: RwLock<HyphaNode>,
    peers: RwLock<Vec<Peer>>,
}

impl HyphaBridge {
    /// Create a bridge with a listening Hypha node and search handler.
    /// Used by `rhizome serve --hypha`.
    pub async fn start_serving(
        engine: EngineHandle,
        hypha_port: u16,
        node_name: String,
    ) -> anyhow::Result<Arc<Self>> {
        let data_dir = Config::data_dir().join("hypha");
        let mut node = HyphaNode::open(NodeConfig {
            data_dir,
            key_created_at: now_unix(),
        })?;

        // Register search handler
        let engine_clone = engine.clone();
        let name = node_name.clone();
        node.on_request("search", move |req| {
            let engine = engine_clone.clone();
            let name = name.clone();
            async move {
                let search_req: SearchRequest = serde_json::from_slice(&req.body)
                    .map_err(|e| hypha::HyphaError::BadRequest(format!("invalid JSON: {e}")))?;

                let mode = match search_req.mode.as_str() {
                    "semantic" => SearchMode::Semantic,
                    "keyword" => SearchMode::Keyword,
                    _ => SearchMode::Hybrid,
                };
                let limit = search_req.limit.min(100);

                let results: Vec<HybridSearchResult> = engine
                    .search(search_req.query.clone(), limit, mode)
                    .await
                    .map_err(|e| hypha::HyphaError::Internal(e.to_string()))?;

                let response = SearchResponse {
                    count: results.len(),
                    results: results.into_iter().map(to_search_item).collect(),
                    node: name,
                    query: search_req.query,
                };

                serde_json::to_vec(&response)
                    .map_err(|e| hypha::HyphaError::Internal(format!("serialize: {e}")))
            }
        })
        .await;

        // Register seed handler
        node.on_request("seed", |req| async move {
            let url = std::str::from_utf8(&req.body)
                .map_err(|e| hypha::HyphaError::BadRequest(format!("invalid UTF-8: {e}")))?;
            // For now, just acknowledge — full seedlist integration comes later
            info!(url, "received seed URL from peer");
            Ok(b"accepted".to_vec())
        })
        .await;

        let addr: SocketAddr = format!("0.0.0.0:{hypha_port}").parse()?;
        let actual_addr = node.listen(addr).await?;
        info!(%actual_addr, "Hypha P2P node listening");

        let bridge = Arc::new(Self {
            node: RwLock::new(node),
            peers: RwLock::new(Vec::new()),
        });

        Ok(bridge)
    }

    /// Create a bridge for client-only operations (search CLI, claim invite).
    /// Does not listen for incoming connections.
    pub fn open_client() -> anyhow::Result<Self> {
        let data_dir = Config::data_dir().join("hypha");
        let node = HyphaNode::open(NodeConfig {
            data_dir,
            key_created_at: now_unix(),
        })?;

        Ok(Self {
            node: RwLock::new(node),
            peers: RwLock::new(Vec::new()),
        })
    }

    /// Create an invite link for a new peer.
    pub fn create_invite(
        &self,
        scopes: Vec<String>,
        max_claims: u32,
        expires_hours: u64,
        connection_hints: Vec<String>,
    ) -> anyhow::Result<CapabilityToken> {
        let node = self.node.blocking_read();
        let token = node.create_invite(InviteConfig {
            scopes,
            max_claims,
            expires_in: Some(Duration::from_secs(expires_hours * 3600)),
            connection_hints,
        })?;
        Ok(token)
    }

    /// Claim an invite link from another node.
    pub async fn claim_invite(&self, link: &str) -> anyhow::Result<()> {
        let node = self.node.read().await;
        let peer = node.claim_invite(link).await?;
        info!(
            scopes = ?peer.scopes,
            "claimed invite, peer added"
        );
        self.peers.write().await.push(peer);
        Ok(())
    }

    /// Revoke a previously issued token.
    pub fn revoke(&self, token_id: &[u8]) -> anyhow::Result<()> {
        let node = self.node.blocking_read();
        node.revoke(token_id)?;
        Ok(())
    }

    /// Search all connected Hypha peers. Returns result sets for fusion.
    pub async fn search_peers(
        &self,
        query: &str,
        limit: usize,
        mode: &str,
    ) -> Vec<Vec<HybridSearchResult>> {
        let peers = self.peers.read().await;
        if peers.is_empty() {
            return Vec::new();
        }

        let request = SearchRequest {
            query: query.to_string(),
            limit,
            mode: mode.to_string(),
        };
        let body = match serde_json::to_vec(&request) {
            Ok(b) => b,
            Err(e) => {
                warn!("failed to serialize search request: {e}");
                return Vec::new();
            }
        };

        let mut result_sets = Vec::new();
        for peer in peers.iter() {
            match peer.request("search", &body).await {
                Ok(response_bytes) => {
                    match serde_json::from_slice::<SearchResponse>(&response_bytes) {
                        Ok(resp) => {
                            debug!(
                                node = resp.node,
                                count = resp.count,
                                "peer search returned results"
                            );
                            let results: Vec<HybridSearchResult> = resp
                                .results
                                .into_iter()
                                .enumerate()
                                .map(|(i, item)| to_hybrid_result(item, i))
                                .collect();
                            result_sets.push(results);
                        }
                        Err(e) => {
                            warn!("failed to parse peer search response: {e}");
                            result_sets.push(Vec::new());
                        }
                    }
                }
                Err(e) => {
                    warn!("peer search request failed: {e}");
                    result_sets.push(Vec::new());
                }
            }
        }
        result_sets
    }

    /// List all known Hypha peers from the store.
    pub fn list_peers(&self) -> anyhow::Result<Vec<HyphaPeerInfo>> {
        let node = self.node.blocking_read();
        let peers = node.store().list_peers()?;
        Ok(peers
            .into_iter()
            .map(|(pubkey, record)| HyphaPeerInfo {
                pubkey_hex: pubkey.iter().map(|b| format!("{b:02x}")).collect(),
                last_addr: record.last_addr.unwrap_or_else(|| "unknown".into()),
                last_seen: record.last_seen,
            })
            .collect())
    }

    /// Get the node's public key as hex.
    pub fn public_key_hex(&self) -> String {
        let node = self.node.blocking_read();
        node.public_key()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Check if there are any known Hypha peers.
    pub fn has_peers(&self) -> bool {
        let node = self.node.blocking_read();
        node.store()
            .list_peers()
            .map(|p: Vec<_>| !p.is_empty())
            .unwrap_or(false)
    }
}

#[derive(Debug)]
pub struct HyphaPeerInfo {
    pub pubkey_hex: String,
    pub last_addr: String,
    pub last_seen: Option<u64>,
}

fn to_search_item(result: HybridSearchResult) -> SearchResultItem {
    SearchResultItem {
        url: result.url,
        title: result.title,
        snippet: result.snippet,
        score: result.score,
        quality_score: result.quality_score,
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

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
