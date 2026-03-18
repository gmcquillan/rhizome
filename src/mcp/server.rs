//! MCP Server implementation
//!
//! Provides an MCP-compatible server that exposes Rhizome's search functionality
//! to AI assistants via JSON-RPC over stdio.

use crate::config::{Config, IndexConfig};
use crate::indexer::{IndexEngine, SearchMode};
use crate::mcp::protocol::*;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use tracing::{debug, error, info};

const PROTOCOL_VERSION: &str = "2024-11-05";
const SERVER_NAME: &str = "rhizome";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct McpServer {
    engine: Option<IndexEngine>,
    config: IndexConfig,
    initialized: bool,
}

impl McpServer {
    pub async fn new(config: IndexConfig) -> Result<Self> {
        // Try to initialize the index engine
        let index_db_path = Config::index_db_path();
        let raw_storage_path = Config::raw_storage_dir();

        let engine = if index_db_path.exists() {
            match IndexEngine::new(config.clone(), &index_db_path, &raw_storage_path).await {
                Ok(engine) => {
                    info!("Index engine initialized successfully");
                    Some(engine)
                }
                Err(e) => {
                    error!("Failed to initialize index engine: {}", e);
                    None
                }
            }
        } else {
            info!("No index database found at {:?}", index_db_path);
            None
        };

        Ok(Self {
            engine,
            config,
            initialized: false,
        })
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

        let result = self
            .handle_request(&request.method, request.params)
            .await;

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
            .map(|p| serde_json::from_value(p))
            .transpose()?
            .ok_or_else(|| anyhow!("Missing initialize params"))?;

        self.initialized = true;

        let result = InitializeResult {
            protocol_version: PROTOCOL_VERSION.to_string(),
            capabilities: ServerCapabilities {
                tools: Some(ToolsCapability { list_changed: false }),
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
        ];

        let result = ToolsListResult { tools };
        Ok(serde_json::to_value(result)?)
    }

    async fn handle_tools_call(&self, params: Option<Value>) -> Result<Value> {
        let call_params: ToolCallParams = params
            .map(|p| serde_json::from_value(p))
            .transpose()?
            .ok_or_else(|| anyhow!("Missing tool call params"))?;

        let result = match call_params.name.as_str() {
            "search" => self.tool_search(call_params.arguments).await,
            "get_stats" => self.tool_get_stats().await,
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

    async fn tool_search(&self, args: Option<Value>) -> Result<Vec<ToolContent>> {
        let engine = self
            .engine
            .as_ref()
            .ok_or_else(|| anyhow!("Search index not available. Run 'rhizome index' first."))?;

        let args = args.unwrap_or(json!({}));

        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required parameter: query"))?;

        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize)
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

        info!("Searching for: '{}' (mode: {:?}, limit: {})", query, mode, limit);

        let results = engine.search(query, limit, mode).await?;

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
                "{}. {}\n   URL: {}\n   Score: {:.4}\n   {}\n\n",
                i + 1,
                result.title,
                result.url,
                result.score,
                result.snippet
            ));
        }

        Ok(vec![ToolContent::text(output)])
    }

    async fn tool_get_stats(&self) -> Result<Vec<ToolContent>> {
        let engine = self
            .engine
            .as_ref()
            .ok_or_else(|| anyhow!("Search index not available. Run 'rhizome index' first."))?;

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
}
