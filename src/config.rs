use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub crawler: CrawlerConfig,
    #[serde(default)]
    pub index: IndexConfig,
    #[serde(default)]
    pub server: ServerConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlerConfig {
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
    #[serde(default = "default_rate_limit")]
    pub rate_limit: f64,
    #[serde(default = "default_max_depth")]
    pub max_depth: u32,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexConfig {
    #[serde(default = "default_ollama_url")]
    pub ollama_url: String,
    #[serde(default = "default_embedding_model")]
    pub embedding_model: String,
    #[serde(default = "default_triage_model")]
    pub triage_model: String,
    #[serde(default = "default_min_quality_for_embedding")]
    pub min_quality_for_embedding: f32,
    #[serde(default = "default_min_content_length_for_embedding")]
    pub min_content_length_for_embedding: usize,
    #[serde(default = "default_enable_triage")]
    pub enable_triage: bool,
    #[serde(default = "default_max_chunks_per_page")]
    pub max_chunks_per_page: usize,
    #[serde(default = "default_bm25_weight_url")]
    pub bm25_weight_url: f64,
    #[serde(default = "default_bm25_weight_title")]
    pub bm25_weight_title: f64,
    #[serde(default = "default_bm25_weight_description")]
    pub bm25_weight_description: f64,
    #[serde(default = "default_bm25_weight_content")]
    pub bm25_weight_content: f64,
    /// When an AND-joined FTS query returns fewer than this many results,
    /// re-query with OR logic and append the extra hits.
    #[serde(default = "default_fts_or_fallback_threshold")]
    pub fts_or_fallback_threshold: usize,
    #[serde(default)]
    pub graph: GraphConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphConfig {
    #[serde(default = "default_graph_enabled")]
    pub enabled: bool,
    #[serde(default = "default_authority_weight")]
    pub authority_weight: f64,
    #[serde(default = "default_entity_weight")]
    pub entity_weight: f64,
    #[serde(default = "default_cohesion_weight")]
    pub cohesion_weight: f64,
}

/// Peer node configuration for cooperative search.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerConfig {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_transport")]
    pub transport: String,
    #[serde(default = "default_http_port")]
    pub http_port: u16,
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub peers: Vec<PeerConfig>,
    /// Port for the Hypha P2P node (QUIC).
    #[serde(default = "default_hypha_port")]
    pub hypha_port: u16,
    /// Enable the Hypha P2P node for peer search.
    #[serde(default)]
    pub hypha_enabled: bool,
}

fn default_hypha_port() -> u16 {
    4433
}

fn default_user_agent() -> String {
    "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)".to_string()
}

fn default_rate_limit() -> f64 {
    1.5
}

fn default_max_depth() -> u32 {
    3
}

fn default_timeout_secs() -> u64 {
    30
}

fn default_max_retries() -> u32 {
    3
}

fn default_max_concurrent() -> usize {
    4
}

fn default_ollama_url() -> String {
    "http://localhost:11434".to_string()
}

fn default_embedding_model() -> String {
    "nomic-embed-text".to_string()
}

fn default_triage_model() -> String {
    "qwen2:1.5b".to_string()
}

fn default_min_quality_for_embedding() -> f32 {
    0.5
}

fn default_min_content_length_for_embedding() -> usize {
    500
}

fn default_enable_triage() -> bool {
    false
}

fn default_max_chunks_per_page() -> usize {
    50
}

fn default_bm25_weight_url() -> f64 {
    1.0
}

fn default_bm25_weight_title() -> f64 {
    5.0
}

fn default_bm25_weight_description() -> f64 {
    2.0
}

fn default_bm25_weight_content() -> f64 {
    1.0
}

fn default_fts_or_fallback_threshold() -> usize {
    7
}

fn default_transport() -> String {
    "stdio".to_string()
}

fn default_graph_enabled() -> bool {
    true
}

fn default_authority_weight() -> f64 {
    0.3
}

fn default_entity_weight() -> f64 {
    0.3
}

fn default_cohesion_weight() -> f64 {
    0.4
}

impl Default for CrawlerConfig {
    fn default() -> Self {
        Self {
            user_agent: default_user_agent(),
            rate_limit: default_rate_limit(),
            max_depth: default_max_depth(),
            timeout_secs: default_timeout_secs(),
            max_retries: default_max_retries(),
            max_concurrent: default_max_concurrent(),
        }
    }
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            ollama_url: default_ollama_url(),
            embedding_model: default_embedding_model(),
            triage_model: default_triage_model(),
            min_quality_for_embedding: default_min_quality_for_embedding(),
            min_content_length_for_embedding: default_min_content_length_for_embedding(),
            enable_triage: default_enable_triage(),
            max_chunks_per_page: default_max_chunks_per_page(),
            bm25_weight_url: default_bm25_weight_url(),
            bm25_weight_title: default_bm25_weight_title(),
            bm25_weight_description: default_bm25_weight_description(),
            bm25_weight_content: default_bm25_weight_content(),
            fts_or_fallback_threshold: default_fts_or_fallback_threshold(),
            graph: GraphConfig::default(),
        }
    }
}

impl Default for GraphConfig {
    fn default() -> Self {
        Self {
            enabled: default_graph_enabled(),
            authority_weight: default_authority_weight(),
            entity_weight: default_entity_weight(),
            cohesion_weight: default_cohesion_weight(),
        }
    }
}

fn default_http_port() -> u16 {
    7890
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            transport: default_transport(),
            http_port: default_http_port(),
            node_name: String::new(),
            peers: Vec::new(),
            hypha_port: default_hypha_port(),
            hypha_enabled: false,
        }
    }
}

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        // Load from file (or defaults), then overlay environment variables.
        // Precedence: env vars > config file > defaults.
        let config_path = Self::config_path();
        let mut config = if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)?;
            toml::from_str(&content)?
        } else {
            Self::default()
        };

        config.apply_env_overrides();
        Ok(config)
    }

    /// Apply environment variable overrides.
    ///
    /// Env var mapping:
    ///   RHIZOME_USER_AGENT       -> crawler.user_agent
    ///   RHIZOME_RATE_LIMIT       -> crawler.rate_limit
    ///   RHIZOME_MAX_DEPTH        -> crawler.max_depth
    ///   RHIZOME_TIMEOUT_SECS     -> crawler.timeout_secs
    ///   RHIZOME_MAX_RETRIES      -> crawler.max_retries
    ///   RHIZOME_OLLAMA_URL       -> index.ollama_url
    ///   RHIZOME_EMBEDDING_MODEL  -> index.embedding_model
    ///   RHIZOME_TRANSPORT        -> server.transport
    ///   RHIZOME_DATA_DIR         -> overrides data directory
    fn apply_env_overrides(&mut self) {
        if let Ok(v) = std::env::var("RHIZOME_USER_AGENT") {
            self.crawler.user_agent = v;
        }
        if let Ok(v) = std::env::var("RHIZOME_RATE_LIMIT") {
            if let Ok(n) = v.parse() {
                self.crawler.rate_limit = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_MAX_DEPTH") {
            if let Ok(n) = v.parse() {
                self.crawler.max_depth = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_TIMEOUT_SECS") {
            if let Ok(n) = v.parse() {
                self.crawler.timeout_secs = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_MAX_RETRIES") {
            if let Ok(n) = v.parse() {
                self.crawler.max_retries = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_MAX_CONCURRENT") {
            if let Ok(n) = v.parse() {
                self.crawler.max_concurrent = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_OLLAMA_URL") {
            self.index.ollama_url = v;
        }
        if let Ok(v) = std::env::var("RHIZOME_EMBEDDING_MODEL") {
            self.index.embedding_model = v;
        }
        if let Ok(v) = std::env::var("RHIZOME_TRIAGE_MODEL") {
            self.index.triage_model = v;
        }
        if let Ok(v) = std::env::var("RHIZOME_MIN_QUALITY_FOR_EMBEDDING") {
            if let Ok(n) = v.parse() {
                self.index.min_quality_for_embedding = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_MIN_CONTENT_LENGTH_FOR_EMBEDDING") {
            if let Ok(n) = v.parse() {
                self.index.min_content_length_for_embedding = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_ENABLE_TRIAGE") {
            if let Ok(b) = v.parse() {
                self.index.enable_triage = b;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_MAX_CHUNKS_PER_PAGE") {
            if let Ok(n) = v.parse() {
                self.index.max_chunks_per_page = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_BM25_WEIGHT_URL") {
            if let Ok(n) = v.parse() {
                self.index.bm25_weight_url = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_BM25_WEIGHT_TITLE") {
            if let Ok(n) = v.parse() {
                self.index.bm25_weight_title = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_BM25_WEIGHT_DESCRIPTION") {
            if let Ok(n) = v.parse() {
                self.index.bm25_weight_description = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_BM25_WEIGHT_CONTENT") {
            if let Ok(n) = v.parse() {
                self.index.bm25_weight_content = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_TRANSPORT") {
            self.server.transport = v;
        }
        if let Ok(v) = std::env::var("RHIZOME_HTTP_PORT") {
            if let Ok(n) = v.parse() {
                self.server.http_port = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_NODE_NAME") {
            self.server.node_name = v;
        }
    }

    pub fn config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rhizome")
            .join("config.toml")
    }

    pub fn data_dir() -> PathBuf {
        if let Ok(v) = std::env::var("RHIZOME_DATA_DIR") {
            return PathBuf::from(v);
        }
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rhizome")
    }

    pub fn raw_storage_dir() -> PathBuf {
        Self::data_dir().join("raw")
    }

    pub fn crawl_db_path() -> PathBuf {
        Self::data_dir().join("crawl.db")
    }

    pub fn index_db_path() -> PathBuf {
        Self::data_dir().join("index.db")
    }

    pub fn seeds_db_path() -> PathBuf {
        Self::data_dir().join("seeds.db")
    }

    pub fn remotes_dir() -> PathBuf {
        Self::data_dir().join("remotes")
    }
}
