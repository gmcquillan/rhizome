//! MCP Server implementation
//!
//! Provides an MCP-compatible server that exposes Rhizome's search functionality
//! to AI assistants via JSON-RPC over stdio.

use crate::config::{Config, IndexConfig};
use crate::db;
use crate::indexer::{IndexEngine, SearchMode};
use crate::mcp::protocol::*;
use crate::seedlist::SeedlistManager;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

const PROTOCOL_VERSION: &str = "2024-11-05";
const SERVER_NAME: &str = "rhizome";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long to wait between engine initialization attempts.
const ENGINE_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// Maximum time to wait for a search operation.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

pub struct McpServer {
    engine: Option<IndexEngine>,
    config: IndexConfig,
    initialized: bool,
    last_engine_attempt: Option<std::time::Instant>,
}

impl McpServer {
    pub async fn new(config: IndexConfig) -> Result<Self> {
        let mut server = Self {
            engine: None,
            config,
            initialized: false,
            last_engine_attempt: None,
        };

        // Try to initialize engine, but don't fail if backends are down
        server.try_init_engine().await;
        Ok(server)
    }

    /// Attempt to initialize the search engine.
    /// Returns true if engine is available, false otherwise.
    async fn try_init_engine(&mut self) -> bool {
        if self.engine.is_some() {
            return true;
        }

        // Rate-limit initialization attempts
        if let Some(last) = self.last_engine_attempt {
            if last.elapsed() < ENGINE_RETRY_INTERVAL {
                return false;
            }
        }

        self.last_engine_attempt = Some(std::time::Instant::now());

        let index_db_path = Config::index_db_path();
        let raw_storage_path = Config::raw_storage_dir();

        if !index_db_path.exists() {
            debug!("No index database found, engine not available");
            return false;
        }

        match IndexEngine::new(self.config.clone(), &index_db_path, &raw_storage_path).await {
            Ok(engine) => {
                info!("Search engine initialized successfully");
                self.engine = Some(engine);
                true
            }
            Err(e) => {
                warn!("Failed to initialize search engine (will retry): {}", e);
                false
            }
        }
    }

    /// Get the engine, attempting initialization if needed.
    async fn get_engine(&mut self) -> Option<&IndexEngine> {
        self.try_init_engine().await;
        self.engine.as_ref()
    }

    /// Run the MCP server, reading from stdin and writing to stdout
    pub async fn run(&mut self) -> Result<()> {
        info!("Starting MCP server on stdio");

        let stdin = io::stdin();
        let mut stdout = io::stdout();

        for line in stdin.lock().lines() {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    error!("Failed to read line: {}", e);
                    continue;
                }
            };

            if line.is_empty() {
                continue;
            }

            debug!("Received: {}", line);

            let response = self.handle_message(&line).await;

            if let Some(resp) = response {
                let output = serde_json::to_string(&resp)?;
                debug!("Sending: {}", output);
                writeln!(stdout, "{}", output)?;
                stdout.flush()?;
            }
        }

        Ok(())
    }

    async fn handle_message(&mut self, message: &str) -> Option<JsonRpcResponse> {
        let request: JsonRpcRequest = match serde_json::from_str(message) {
            Ok(req) => req,
            Err(e) => {
                error!("Failed to parse request: {}", e);
                return Some(JsonRpcResponse::error(
                    None,
                    PARSE_ERROR,
                    &format!("Parse error: {}", e),
                ));
            }
        };

        // Notifications (no id) don't get responses
        if request.id.is_none() {
            self.handle_notification(&request.method, request.params)
                .await;
            return None;
        }

        let result = self.handle_request(&request.method, request.params).await;

        Some(match result {
            Ok(value) => JsonRpcResponse::success(request.id, value),
            Err(e) => JsonRpcResponse::error(request.id, INTERNAL_ERROR, &e.to_string()),
        })
    }

    async fn handle_notification(&mut self, method: &str, _params: Option<Value>) {
        match method {
            "notifications/initialized" => {
                info!("Client initialized notification received");
            }
            "notifications/cancelled" => {
                debug!("Request cancelled notification received");
            }
            _ => {
                debug!("Unknown notification: {}", method);
            }
        }
    }

    async fn handle_request(&mut self, method: &str, params: Option<Value>) -> Result<Value> {
        match method {
            "initialize" => self.handle_initialize(params),
            "tools/list" => self.handle_tools_list(),
            "tools/call" => self.handle_tools_call(params).await,
            "ping" => Ok(json!({})),
            _ => Err(anyhow!("Method not found: {}", method)),
        }
    }

    fn handle_initialize(&mut self, params: Option<Value>) -> Result<Value> {
        let _params: InitializeParams = params
            .map(serde_json::from_value)
            .transpose()?
            .ok_or_else(|| anyhow!("Missing initialize params"))?;

        self.initialized = true;

        let result = InitializeResult {
            protocol_version: PROTOCOL_VERSION.to_string(),
            capabilities: ServerCapabilities {
                tools: Some(ToolsCapability {
                    list_changed: false,
                }),
            },
            server_info: ServerInfo {
                name: SERVER_NAME.to_string(),
                version: SERVER_VERSION.to_string(),
            },
        };

        Ok(serde_json::to_value(result)?)
    }

    fn handle_tools_list(&self) -> Result<Value> {
        let tools = vec![
            Tool {
                name: "search".to_string(),
                description: "Search the indexed web content using hybrid search (combining semantic and keyword search). Returns relevant pages matching the query.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "The search query to find relevant content"
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum number of results to return (default: 10)",
                            "default": 10
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["hybrid", "semantic", "keyword"],
                            "description": "Search mode: 'hybrid' combines semantic and keyword search (recommended), 'semantic' uses vector similarity only, 'keyword' uses BM25 only",
                            "default": "hybrid"
                        }
                    },
                    "required": ["query"]
                }),
            },
            Tool {
                name: "get_stats".to_string(),
                description: "Get statistics about the search index including number of indexed pages and documents.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {},
                    "required": []
                }),
            },
            Tool {
                name: "add_seed".to_string(),
                description: "Add a URL to a seed profile for future crawling. Creates the profile if it doesn't exist.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "url": {
                            "type": "string",
                            "description": "The URL to add to the seed profile"
                        },
                        "profile": {
                            "type": "string",
                            "description": "The seed profile name to add the URL to"
                        }
                    },
                    "required": ["url", "profile"]
                }),
            },
            Tool {
                name: "graph_explore".to_string(),
                description: "Explore the graph neighborhood of a URL. Returns backlinks, outlinks, associated entities, and/or similar pages depending on the selected layer.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "url": {
                            "type": "string",
                            "description": "The URL to explore"
                        },
                        "depth": {
                            "type": "integer",
                            "description": "How many hops to explore (default: 1, max: 3)",
                            "default": 1,
                            "minimum": 1,
                            "maximum": 3
                        },
                        "layer": {
                            "type": "string",
                            "enum": ["links", "entities", "similar", "all"],
                            "description": "Which graph layer to explore: 'links' (link graph), 'entities' (entity graph), 'similar' (similarity graph), or 'all'",
                            "default": "all"
                        }
                    },
                    "required": ["url"]
                }),
            },
            Tool {
                name: "find_connections".to_string(),
                description: "Find connections between two URLs, including direct links and shared entities.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "url_a": {
                            "type": "string",
                            "description": "The first URL"
                        },
                        "url_b": {
                            "type": "string",
                            "description": "The second URL"
                        }
                    },
                    "required": ["url_a", "url_b"]
                }),
            },
            Tool {
                name: "related_entities".to_string(),
                description: "Search for named entities (concepts, organisations, technologies, etc.) and the pages they appear on.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Search term to match against entity names"
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum number of entities to return (default: 10)",
                            "default": 10
                        }
                    },
                    "required": ["query"]
                }),
            },
        ];

        let result = ToolsListResult { tools };
        Ok(serde_json::to_value(result)?)
    }

    async fn handle_tools_call(&mut self, params: Option<Value>) -> Result<Value> {
        let call_params: ToolCallParams = params
            .map(serde_json::from_value)
            .transpose()?
            .ok_or_else(|| anyhow!("Missing tool call params"))?;

        let result = match call_params.name.as_str() {
            "search" => self.tool_search(call_params.arguments).await,
            "get_stats" => self.tool_get_stats().await,
            "add_seed" => self.tool_add_seed(call_params.arguments),
            "graph_explore" => self.tool_graph_explore(call_params.arguments).await,
            "find_connections" => self.tool_find_connections(call_params.arguments).await,
            "related_entities" => self.tool_related_entities(call_params.arguments).await,
            _ => Err(anyhow!("Unknown tool: {}", call_params.name)),
        };

        match result {
            Ok(content) => Ok(serde_json::to_value(ToolCallResult {
                content,
                is_error: None,
            })?),
            Err(e) => Ok(serde_json::to_value(ToolCallResult {
                content: vec![ToolContent::text(format!("Error: {}", e))],
                is_error: Some(true),
            })?),
        }
    }

    async fn tool_search(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
        let engine = match self.get_engine().await {
            Some(e) => e,
            None => {
                return Err(anyhow!(
                "Search index not available. Ensure Qdrant and Ollama are running, then try again."
            ))
            }
        };

        let args = args.unwrap_or(json!({}));

        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: query"))?;

        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).min(100))
            .unwrap_or(10);

        let mode_str = args
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("hybrid");

        let mode = match mode_str {
            "semantic" | "vector" => SearchMode::Semantic,
            "keyword" | "bm25" => SearchMode::Keyword,
            _ => SearchMode::Hybrid,
        };

        info!(
            "Searching for: '{}' (mode: {:?}, limit: {})",
            query, mode, limit
        );

        let results = timeout(SEARCH_TIMEOUT, engine.search(query, limit, mode))
            .await
            .map_err(|_| {
                anyhow!(
                    "Search timed out after {} seconds",
                    SEARCH_TIMEOUT.as_secs()
                )
            })??;

        if results.is_empty() {
            return Ok(vec![ToolContent::text(format!(
                "No results found for: {}",
                query
            ))]);
        }

        // Format results as readable text
        let mut output = format!("Found {} results for: {}\n\n", results.len(), query);

        for (i, result) in results.iter().enumerate() {
            output.push_str(&format!(
                "{}. {}\n   URL: {}\n   Score: {:.4}  Quality: {:.2}\n   {}\n\n",
                i + 1,
                result.title,
                result.url,
                result.score,
                result.quality_score,
                result.snippet
            ));
        }

        Ok(vec![ToolContent::text(output)])
    }

    fn tool_add_seed(&self, args: Option<Value>) -> Result<Vec<ToolContent>> {
        let args = args.unwrap_or(json!({}));

        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: url"))?;

        let profile = args
            .get("profile")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: profile"))?;

        let seeds_db_path = Config::seeds_db_path();
        let conn = db::init_seeds_db(&seeds_db_path)?;
        let mgr = SeedlistManager::new(conn);

        let urls = vec![url.to_string()];
        let count = mgr.add_seeds(profile, &urls)?;

        let msg = if count > 0 {
            format!("Added '{}' to seed profile '{}'", url, profile)
        } else {
            format!("URL '{}' already exists in profile '{}'", url, profile)
        };

        info!("{}", msg);
        Ok(vec![ToolContent::text(msg)])
    }

    async fn tool_get_stats(&mut self) -> Result<Vec<ToolContent>> {
        let engine = match self.get_engine().await {
            Some(e) => e,
            None => {
                return Err(anyhow!(
                "Search index not available. Ensure Qdrant and Ollama are running, then try again."
            ))
            }
        };

        let fts_stats = engine.get_fts_stats()?;
        let vector_stats = engine.get_vector_stats().await?;

        let output = format!(
            "Rhizome Index Statistics\n\
             ========================\n\
             Full-Text Search:\n\
             - Documents indexed: {}\n\
             - Total content size: {} bytes\n\n\
             Vector Search:\n\
             - Points in collection: {}\n\n\
             Services:\n\
             - Ollama: {}\n\
             - Qdrant: {}",
            fts_stats.document_count,
            fts_stats.total_content_length,
            vector_stats.points_count,
            self.config.ollama_url,
            self.config.qdrant_url,
        );

        Ok(vec![ToolContent::text(output)])
    }

    async fn tool_graph_explore(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
        let engine = match self.get_engine().await {
            Some(e) => e,
            None => return Err(anyhow!("Search index not available.")),
        };

        let args = args.unwrap_or(json!({}));

        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: url"))?;

        let depth = args
            .get("depth")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).min(3))
            .unwrap_or(1);

        let layer = args
            .get("layer")
            .and_then(|v| v.as_str())
            .unwrap_or("all");

        let conn = engine.fts_conn();

        // Look up page_id for the URL (needed for outlinks)
        let page_id_result: Result<String, rusqlite::Error> = conn.query_row(
            "SELECT page_id FROM pages WHERE url = ?1",
            rusqlite::params![url],
            |row| row.get(0),
        );

        let mut output = format!("Graph neighborhood of: {}\nDepth: {}, Layer: {}\n\n", url, depth, layer);

        let show_links = layer == "links" || layer == "all";
        let show_entities = layer == "entities" || layer == "all";

        // Link layer
        if show_links {
            output.push_str("=== Link Graph ===\n\n");

            // Backlinks
            match crate::indexer::graph::get_backlinks(conn, url, 20) {
                Ok(backlinks) if !backlinks.is_empty() => {
                    output.push_str(&format!("Backlinks ({}):\n", backlinks.len()));
                    for bl in &backlinks {
                        let anchor = bl.anchor_text.as_deref().unwrap_or("(no anchor)");
                        output.push_str(&format!("  <- {} [{}]\n     \"{}\"\n", bl.source_url, bl.source_title, anchor));
                    }
                    output.push('\n');
                }
                Ok(_) => {
                    output.push_str("Backlinks: none found\n\n");
                }
                Err(e) => {
                    output.push_str(&format!("Backlinks: error querying ({e})\n\n"));
                }
            }

            // Outlinks (requires page_id)
            match &page_id_result {
                Ok(page_id_str) => {
                    if let Ok(page_id) = page_id_str.parse::<uuid::Uuid>() {
                        match crate::indexer::graph::get_outlinks(conn, page_id, 20) {
                            Ok(outlinks) if !outlinks.is_empty() => {
                                output.push_str(&format!("Outlinks ({}):\n", outlinks.len()));
                                for ol in &outlinks {
                                    let anchor = ol.anchor_text.as_deref().unwrap_or("(no anchor)");
                                    let title = ol.target_title.as_deref().unwrap_or("(not indexed)");
                                    output.push_str(&format!("  -> {} [{}]\n     \"{}\"\n", ol.target_url, title, anchor));
                                }
                                output.push('\n');
                            }
                            Ok(_) => {
                                output.push_str("Outlinks: none found\n\n");
                            }
                            Err(e) => {
                                output.push_str(&format!("Outlinks: error querying ({e})\n\n"));
                            }
                        }
                    }
                }
                Err(_) => {
                    output.push_str("Outlinks: URL not found in index\n\n");
                }
            }

            // Depth > 1: note limitation
            if depth > 1 {
                output.push_str("(Note: multi-hop expansion not yet implemented; showing depth 1)\n\n");
            }
        }

        // Entity layer
        if show_entities {
            output.push_str("=== Entity Graph ===\n\n");
            match &page_id_result {
                Ok(page_id_str) => {
                    match crate::indexer::entity_extractor::get_page_entities(conn, page_id_str) {
                        Ok(entities) if !entities.is_empty() => {
                            output.push_str(&format!("Entities ({}):\n", entities.len()));
                            for e in &entities {
                                output.push_str(&format!(
                                    "  - {} [{}] (mentions: {}, confidence: {:.2})\n",
                                    e.name, e.entity_type, e.mention_count, e.confidence
                                ));
                            }
                            output.push('\n');
                        }
                        Ok(_) => {
                            output.push_str("Entities: none found\n\n");
                        }
                        Err(e) => {
                            output.push_str(&format!("Entities: error querying ({e})\n\n"));
                        }
                    }
                }
                Err(_) => {
                    output.push_str("Entities: URL not found in index\n\n");
                }
            }
        }

        // Similarity layer
        if layer == "similar" || layer == "all" {
            output.push_str("=== Similarity Graph ===\n");
            output.push_str("(Similarity graph not populated — run 'rhizome build-similarity' to populate)\n\n");
        }

        Ok(vec![ToolContent::text(output)])
    }

    async fn tool_find_connections(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
        let engine = match self.get_engine().await {
            Some(e) => e,
            None => return Err(anyhow!("Search index not available.")),
        };

        let args = args.unwrap_or(json!({}));

        let url_a = args
            .get("url_a")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: url_a"))?;

        let url_b = args
            .get("url_b")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: url_b"))?;

        let conn = engine.fts_conn();

        let mut output = format!("Connections between:\n  A: {}\n  B: {}\n\n", url_a, url_b);

        // Look up page IDs for both URLs
        let page_id_a: Option<String> = conn.query_row(
            "SELECT page_id FROM pages WHERE url = ?1",
            rusqlite::params![url_a],
            |row| row.get(0),
        ).ok();

        let page_id_b: Option<String> = conn.query_row(
            "SELECT page_id FROM pages WHERE url = ?1",
            rusqlite::params![url_b],
            |row| row.get(0),
        ).ok();

        // Check direct link A -> B
        output.push_str("=== Direct Links ===\n\n");
        if let Some(ref pid_a) = page_id_a {
            if let Ok(page_uuid) = pid_a.parse::<uuid::Uuid>() {
                let a_to_b: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM link_edges WHERE source_page_id = ?1 AND target_url = ?2",
                    rusqlite::params![pid_a, url_b],
                    |row| row.get(0),
                ).unwrap_or(0);

                if a_to_b > 0 {
                    output.push_str(&format!("  A -> B: YES (A links to B)\n"));
                } else {
                    output.push_str("  A -> B: no direct link\n");
                }

                // Check B -> A
                let b_to_a: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM link_edges le JOIN pages p ON p.page_id = le.source_page_id WHERE p.url = ?1 AND le.target_url = ?2",
                    rusqlite::params![url_b, url_a],
                    |row| row.get(0),
                ).unwrap_or(0);

                if b_to_a > 0 {
                    output.push_str("  B -> A: YES (B links to A)\n");
                } else {
                    output.push_str("  B -> A: no direct link\n");
                }

                // Suppress unused variable warning
                let _ = page_uuid;
            }
        } else {
            output.push_str("  A not found in index\n");
        }
        output.push('\n');

        // Shared entities
        output.push_str("=== Shared Entities ===\n\n");
        match (page_id_a.as_deref(), page_id_b.as_deref()) {
            (Some(pid_a), Some(pid_b)) => {
                match crate::indexer::entity_extractor::get_shared_entities(conn, pid_a, pid_b) {
                    Ok(shared) if !shared.is_empty() => {
                        output.push_str(&format!("Shared entities ({}):\n", shared.len()));
                        for e in &shared {
                            output.push_str(&format!("  - {} [{}]\n", e.name, e.entity_type));
                        }
                        output.push('\n');
                    }
                    Ok(_) => {
                        output.push_str("No shared entities found.\n\n");
                    }
                    Err(e) => {
                        output.push_str(&format!("Error querying shared entities: {e}\n\n"));
                    }
                }
            }
            _ => {
                output.push_str("One or both URLs not found in index; cannot compare entities.\n\n");
            }
        }

        Ok(vec![ToolContent::text(output)])
    }

    async fn tool_related_entities(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
        let engine = match self.get_engine().await {
            Some(e) => e,
            None => return Err(anyhow!("Search index not available.")),
        };

        let args = args.unwrap_or(json!({}));

        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: query"))?;

        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).min(100))
            .unwrap_or(10);

        let conn = engine.fts_conn();

        let entities = crate::indexer::entity_extractor::search_entities(conn, query, limit)?;

        if entities.is_empty() {
            return Ok(vec![ToolContent::text(format!(
                "No entities found matching: {}",
                query
            ))]);
        }

        let mut output = format!("Entities matching '{}' ({} found):\n\n", query, entities.len());

        for entity in &entities {
            output.push_str(&format!(
                "{} [{}] — {} page(s)\n",
                entity.name, entity.entity_type, entity.page_count
            ));

            // Get pages for this entity (up to 5 per entity)
            match crate::indexer::entity_extractor::get_pages_for_entity(conn, entity.entity_id, 5) {
                Ok(pages) if !pages.is_empty() => {
                    for page in &pages {
                        output.push_str(&format!(
                            "  - {} ({})\n",
                            page.title, page.url
                        ));
                    }
                }
                _ => {}
            }
            output.push('\n');
        }

        Ok(vec![ToolContent::text(output)])
    }
}
