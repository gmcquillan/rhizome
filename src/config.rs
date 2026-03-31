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
    #[serde(default = "default_qdrant_url")]
    pub qdrant_url: String,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_transport")]
    pub transport: String,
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

fn default_qdrant_url() -> String {
    "http://localhost:6334".to_string()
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
            qdrant_url: default_qdrant_url(),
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

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            transport: default_transport(),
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
    ///   RHIZOME_QDRANT_URL       -> index.qdrant_url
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
        if let Ok(v) = std::env::var("RHIZOME_QDRANT_URL") {
            self.index.qdrant_url = v;
        }
        if let Ok(v) = std::env::var("RHIZOME_TRANSPORT") {
            self.server.transport = v;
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
}
