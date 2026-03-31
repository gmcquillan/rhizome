use crate::config::{Config, IndexConfig};
use crate::db;
use crate::indexer::{FtsStats, HybridSearchResult, IndexEngine, SearchMode, VecStoreStats};
use crate::seedlist::SeedlistManager;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tower_http::cors::CorsLayer;
use tracing::{error, info};

// === Engine handle (message-passing to a dedicated task) ===

/// A request sent to the engine task.
pub enum EngineRequest {
    Search {
        query: String,
        limit: usize,
        mode: SearchMode,
        reply: oneshot::Sender<anyhow::Result<Vec<HybridSearchResult>>>,
    },
    Stats {
        reply: oneshot::Sender<anyhow::Result<(FtsStats, VecStoreStats)>>,
    },
}

/// Handle to the engine task. Cloneable and Send+Sync safe.
#[derive(Clone)]
pub struct EngineHandle {
    tx: mpsc::Sender<EngineRequest>,
}

impl EngineHandle {
    /// Spawn the engine task and return a handle.
    pub fn spawn(engine: IndexEngine) -> Self {
        let (tx, mut rx) = mpsc::channel::<EngineRequest>(32);

        // The engine lives in a dedicated tokio task.
        // Since IndexEngine is !Sync, we use LocalSet.
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to build runtime for engine task");

            rt.block_on(async move {
                while let Some(req) = rx.recv().await {
                    match req {
                        EngineRequest::Search {
                            query,
                            limit,
                            mode,
                            reply,
                        } => {
                            let result = engine.search(&query, limit, mode).await;
                            let _ = reply.send(result);
                        }
                        EngineRequest::Stats { reply } => {
                            let fts = engine.get_fts_stats();
                            let vec = engine.get_vec_stats();
                            let result = match (fts, vec) {
                                (Ok(f), Ok(v)) => Ok((f, v)),
                                (Err(e), _) | (_, Err(e)) => Err(e),
                            };
                            let _ = reply.send(result);
                        }
                    }
                }
            });
        });

        Self { tx }
    }

    pub async fn search(
        &self,
        query: String,
        limit: usize,
        mode: SearchMode,
    ) -> anyhow::Result<Vec<HybridSearchResult>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(EngineRequest::Search {
                query,
                limit,
                mode,
                reply,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Engine task is gone"))?;
        rx.await.map_err(|_| anyhow::anyhow!("Engine task dropped reply"))?
    }

    async fn stats(&self) -> anyhow::Result<(FtsStats, VecStoreStats)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(EngineRequest::Stats { reply })
            .await
            .map_err(|_| anyhow::anyhow!("Engine task is gone"))?;
        rx.await.map_err(|_| anyhow::anyhow!("Engine task dropped reply"))?
    }
}

// === App state ===

struct AppState {
    engine: Option<EngineHandle>,
    config: IndexConfig,
    node_name: String,
    port: u16,
}

/// Start the HTTP search server.
/// If engine is None, search/stats endpoints return errors but seed/bookmarklet still work.
pub async fn start_server(
    engine: Option<IndexEngine>,
    config: IndexConfig,
    node_name: String,
    port: u16,
) -> anyhow::Result<()> {
    let handle = engine.map(EngineHandle::spawn);
    start_server_with_handle(handle, config, node_name, port).await
}

/// Start the HTTP server with a pre-existing EngineHandle (for sharing with Hypha).
pub async fn start_server_with_handle(
    handle: Option<EngineHandle>,
    config: IndexConfig,
    node_name: String,
    port: u16,
) -> anyhow::Result<()> {
    let state = Arc::new(AppState {
        engine: handle,
        config,
        node_name,
        port,
    });

    let app = Router::new()
        .route("/api/search", post(handle_search))
        .route("/api/seed", post(handle_add_seed))
        .route("/api/seed/add", get(handle_seed_via_get))
        .route("/api/seed/bookmarklet", get(handle_bookmarklet))
        .route("/api/health", get(handle_health))
        .route("/api/stats", get(handle_stats))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr = format!("0.0.0.0:{}", port);
    info!("HTTP server listening on {}", addr);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

// === Request/Response types ===

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default = "default_mode")]
    pub mode: String,
}

fn default_limit() -> usize {
    10
}

fn default_mode() -> String {
    "hybrid".to_string()
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchResponse {
    pub results: Vec<SearchResultItem>,
    pub node: String,
    pub query: String,
    pub count: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SearchResultItem {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub score: f64,
    pub quality_score: f32,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub node: String,
    pub version: String,
    pub status: String,
}

#[derive(Debug, Serialize)]
pub struct StatsResponse {
    pub node: String,
    pub fts_documents: usize,
    pub vector_points: u64,
    pub embedding_model: String,
}

#[derive(Debug, Deserialize)]
struct AddSeedRequest {
    url: String,
    #[serde(default = "default_profile")]
    profile: String,
    #[allow(dead_code)]
    title: Option<String>,
}

fn default_profile() -> String {
    "reading".to_string()
}

#[derive(Debug, Serialize)]
struct AddSeedResponse {
    added: bool,
    url: String,
    profile: String,
    message: String,
}

// === Error type ===

struct AppError(StatusCode, String);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

// === Handlers ===

async fn handle_search(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, AppError> {
    let mode = match req.mode.as_str() {
        "semantic" | "vector" => SearchMode::Semantic,
        "keyword" | "bm25" => SearchMode::Keyword,
        _ => SearchMode::Hybrid,
    };

    let limit = req.limit.min(100);

    let engine = state.engine.as_ref().ok_or_else(|| {
        AppError(
            StatusCode::SERVICE_UNAVAILABLE,
            "Search engine not available (Ollama not running?)".to_string(),
        )
    })?;

    let results = engine
        .search(req.query.clone(), limit, mode)
        .await
        .map_err(|e| {
            error!("Search error: {}", e);
            AppError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Search failed: {}", e),
            )
        })?;

    let items: Vec<SearchResultItem> = results.into_iter().map(from_hybrid_result).collect();
    let count = items.len();

    Ok(Json(SearchResponse {
        results: items,
        node: state.node_name.clone(),
        query: req.query,
        count,
    }))
}

async fn handle_health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        node: state.node_name.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        status: "ok".to_string(),
    })
}

async fn handle_stats(
    State(state): State<Arc<AppState>>,
) -> Result<Json<StatsResponse>, AppError> {
    let engine = state.engine.as_ref().ok_or_else(|| {
        AppError(
            StatusCode::SERVICE_UNAVAILABLE,
            "Search engine not available (Ollama not running?)".to_string(),
        )
    })?;

    let (fts_stats, vec_stats) = engine.stats().await.map_err(|e| {
        AppError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Stats error: {}", e),
        )
    })?;

    Ok(Json(StatsResponse {
        node: state.node_name.clone(),
        fts_documents: fts_stats.document_count,
        vector_points: vec_stats.chunk_count,
        embedding_model: state.config.embedding_model.clone(),
    }))
}

async fn handle_add_seed(
    State(_state): State<Arc<AppState>>,
    Json(req): Json<AddSeedRequest>,
) -> Result<Json<AddSeedResponse>, AppError> {
    let seeds_db_path = Config::seeds_db_path();
    let conn = db::init_seeds_db(&seeds_db_path).map_err(|e| {
        AppError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to open seeds database: {}", e),
        )
    })?;
    let mgr = SeedlistManager::new(conn);

    let urls = vec![req.url.clone()];
    let count = mgr.add_seeds(&req.profile, &urls).map_err(|e| {
        AppError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to add seed: {}", e),
        )
    })?;

    let added = count > 0;
    let message = if added {
        format!("Added '{}' to profile '{}'", req.url, req.profile)
    } else {
        format!("'{}' already exists in profile '{}'", req.url, req.profile)
    };

    info!("{}", message);

    Ok(Json(AddSeedResponse {
        added,
        url: req.url,
        profile: req.profile,
        message,
    }))
}

#[derive(Debug, Deserialize)]
struct SeedQueryParams {
    url: String,
    #[serde(default = "default_profile")]
    profile: String,
    #[allow(dead_code)]
    title: Option<String>,
}

/// GET-based seed endpoint — used by the bookmarklet to avoid CSP issues.
/// Opens as a new page on localhost, adds the seed, shows a confirmation that auto-closes.
async fn handle_seed_via_get(
    State(_state): State<Arc<AppState>>,
    Query(params): Query<SeedQueryParams>,
) -> Html<String> {
    let seeds_db_path = Config::seeds_db_path();
    let (added, message) = match db::init_seeds_db(&seeds_db_path) {
        Ok(conn) => {
            let mgr = SeedlistManager::new(conn);
            let urls = vec![params.url.clone()];
            match mgr.add_seeds(&params.profile, &urls) {
                Ok(count) => {
                    let added = count > 0;
                    let msg = if added {
                        format!("Added to '{}'", params.profile)
                    } else {
                        "Already saved".to_string()
                    };
                    info!("Seed via bookmarklet: {} -> {} ({})", params.url, params.profile, msg);
                    (added, msg)
                }
                Err(e) => (false, format!("Error: {}", e)),
            }
        }
        Err(e) => (false, format!("DB error: {}", e)),
    };

    let icon = if added { "\u{2713}" } else { "\u{2139}" };
    let color = if added { "#2d6a4f" } else { "#555" };
    let title_escaped = params.url.replace('&', "&amp;").replace('<', "&lt;");

    Html(format!(
        r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Rhizome</title>
<style>body{{font-family:system-ui;background:{color};color:#fff;display:flex;align-items:center;justify-content:center;height:100vh;margin:0}}
.card{{text-align:center;padding:32px}}.icon{{font-size:48px;margin-bottom:12px}}.msg{{font-size:18px;margin-bottom:8px}}.url{{font-size:12px;opacity:0.7;word-break:break-all;max-width:400px}}</style>
</head><body><div class="card"><div class="icon">{icon}</div><div class="msg">{message}</div><div class="url">{title_escaped}</div></div>
<script>setTimeout(()=>window.close(),1500)</script></body></html>"#
    ))
}

async fn handle_bookmarklet(
    State(state): State<Arc<AppState>>,
) -> Html<String> {
    let port = state.port;
    // Bookmarklet opens a small popup to localhost — avoids CSP/CORS issues entirely
    let bookmarklet = format!(
        "javascript:void(window.open('http://localhost:{port}/api/seed/add?url='+encodeURIComponent(location.href)+'&profile=reading&title='+encodeURIComponent(document.title),'rhizome','width=420,height=220'))"
    );

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Rhizome Bookmarklet</title>
<style>
  body {{ font-family: system-ui, sans-serif; max-width: 640px; margin: 40px auto; padding: 0 20px; color: #e0e0e0; background: #0f0f1a; }}
  h1 {{ color: #a0c4ff; }}
  .bookmarklet {{ display: inline-block; background: #1a1a2e; color: #a0c4ff; padding: 10px 20px; border-radius: 8px; text-decoration: none; font-size: 16px; border: 1px solid #333; cursor: grab; margin: 16px 0; }}
  .bookmarklet:hover {{ background: #252540; }}
  .instructions {{ background: #1a1a2e; padding: 16px 20px; border-radius: 8px; margin: 16px 0; }}
  .instructions li {{ margin: 8px 0; }}
  code {{ background: #252540; padding: 2px 6px; border-radius: 4px; }}
  .note {{ color: #888; font-size: 14px; }}
</style>
</head>
<body>
<h1>Rhizome Bookmarklet</h1>
<p>Drag this button to your Firefox bookmarks toolbar:</p>

<p><a class="bookmarklet" href="{bookmarklet}">Save to Rhizome</a></p>

<div class="instructions">
<strong>Setup:</strong>
<ol>
<li>Make sure the bookmarks toolbar is visible in Firefox (<code>View &gt; Toolbars &gt; Bookmarks Toolbar</code> or press <code>Ctrl+Shift+B</code>)</li>
<li>Drag the <strong>"Save to Rhizome"</strong> button above to your bookmarks toolbar</li>
<li>Visit any page and click the bookmarklet to add it to your <code>reading</code> seed profile</li>
</ol>
</div>

<div class="instructions">
<strong>How it works:</strong>
<ul>
<li>Clicking the bookmarklet opens a small popup that saves the URL to Rhizome</li>
<li>The popup auto-closes after 1.5 seconds</li>
<li>The URL is added to the <code>reading</code> seed profile</li>
<li>Run <code>rhizome crawl --profile reading</code> to crawl your saved pages</li>
<li>Then <code>rhizome index</code> to make them searchable</li>
</ul>
</div>

<p class="note">Rhizome HTTP server must be running (<code>rhizome serve --http</code>) for the bookmarklet to work.</p>
</body>
</html>"#
    );

    Html(html)
}

fn from_hybrid_result(r: HybridSearchResult) -> SearchResultItem {
    SearchResultItem {
        url: r.url,
        title: r.title,
        snippet: r.snippet,
        score: r.score,
        quality_score: r.quality_score,
    }
}
