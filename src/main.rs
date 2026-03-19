use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use rhizome::config::Config;
use rhizome::crawler::{CrawlEngine, CrawlOptions, DomainScope};
use rhizome::indexer::{IndexEngine, SearchMode};
use rhizome::mcp::McpServer;
use tracing::{info, Level};
use tracing_subscriber::FmtSubscriber;

#[derive(Parser)]
#[command(name = "rhizome")]
#[command(about = "Self-hosted web crawler and search engine")]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start or manage crawling jobs
    Crawl {
        /// Seed URLs to start crawling from
        #[arg(required = true)]
        urls: Vec<String>,

        /// Maximum crawl depth from seed URLs
        #[arg(short, long, default_value = "3")]
        depth: u32,

        /// Requests per second rate limit
        #[arg(short, long, default_value = "1.5")]
        rate_limit: f64,

        /// Domain scope for link following
        #[arg(short, long, value_enum, default_value = "same-domain")]
        scope: ScopeArg,

        /// User-Agent string to use
        #[arg(short, long)]
        user_agent: Option<String>,

        /// Enable verbose output
        #[arg(short, long)]
        verbose: bool,

        /// Don't respect noindex meta tags
        #[arg(long)]
        ignore_noindex: bool,

        /// Maximum concurrent requests
        #[arg(short = 'j', long, default_value = "4")]
        concurrency: usize,
    },

    /// Process crawled pages into searchable index
    Index {
        /// Enable verbose output
        #[arg(short, long)]
        verbose: bool,
    },

    /// Query the index
    Search {
        /// Search query
        query: String,

        /// Number of results to return
        #[arg(short, long, default_value = "10")]
        limit: usize,

        /// Search mode: hybrid, semantic, or keyword
        #[arg(short, long, value_enum, default_value = "hybrid")]
        mode: SearchModeArg,

        /// Enable verbose output
        #[arg(short, long)]
        verbose: bool,
    },

    /// Run MCP server for AI assistant integration
    Serve {
        /// Enable verbose output (logged to stderr)
        #[arg(short, long)]
        verbose: bool,
    },

    /// Show crawl statistics
    Stats,

    /// List indexed URLs
    List {
        /// Show detailed information
        #[arg(short, long)]
        verbose: bool,
    },

    /// Remove a URL from the index
    Delete {
        /// URL to remove
        url: String,
    },

    /// Reset the corpus (remove crawled and indexed data)
    Reset {
        /// What to reset
        #[command(subcommand)]
        target: ResetTarget,
    },

    /// Crawl and index a URL in one step
    Sync {
        /// URL to crawl and index
        url: String,

        /// Maximum crawl depth
        #[arg(short, long, default_value = "2")]
        depth: u32,

        /// Enable verbose output
        #[arg(short, long)]
        verbose: bool,
    },
}

#[derive(Clone, ValueEnum)]
enum ScopeArg {
    /// Only follow links to the exact same host
    SameHost,
    /// Follow links to subdomains of the seed domain
    SameDomain,
    /// Follow all links (no restriction)
    Any,
}

impl From<ScopeArg> for DomainScope {
    fn from(arg: ScopeArg) -> Self {
        match arg {
            ScopeArg::SameHost => DomainScope::SameHost,
            ScopeArg::SameDomain => DomainScope::SameDomain,
            ScopeArg::Any => DomainScope::Any,
        }
    }
}

#[derive(Clone, ValueEnum)]
enum SearchModeArg {
    /// Combine vector and keyword search (recommended)
    Hybrid,
    /// Vector similarity search only
    Semantic,
    /// BM25 keyword search only
    Keyword,
}

impl From<SearchModeArg> for SearchMode {
    fn from(arg: SearchModeArg) -> Self {
        match arg {
            SearchModeArg::Hybrid => SearchMode::Hybrid,
            SearchModeArg::Semantic => SearchMode::Semantic,
            SearchModeArg::Keyword => SearchMode::Keyword,
        }
    }
}

#[derive(Subcommand)]
enum ResetTarget {
    /// Remove everything — crawl data, index, and vectors
    All,
    /// Remove a domain from crawl data, index, and vectors
    Domain {
        /// Domain to remove (e.g. "example.com")
        domain: String,
    },
    /// Remove all indexed data but keep crawl data (re-index from scratch)
    Index,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Crawl {
            urls,
            depth,
            rate_limit,
            scope,
            user_agent,
            verbose,
            ignore_noindex,
            concurrency,
        } => {
            // Setup logging
            let level = if verbose { Level::DEBUG } else { Level::INFO };
            let subscriber = FmtSubscriber::builder()
                .with_max_level(level)
                .with_target(false)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            // Load config
            let mut config = Config::load()?;

            // Override with CLI arguments
            config.crawler.max_depth = depth;
            config.crawler.rate_limit = rate_limit;
            if let Some(ua) = user_agent {
                config.crawler.user_agent = ua;
            }
            config.crawler.max_concurrent = concurrency;

            let options = CrawlOptions {
                max_depth: depth,
                domain_scope: scope.into(),
                respect_noindex: !ignore_noindex,
            };

            let data_dir = Config::data_dir();
            info!("Data directory: {}", data_dir.display());
            info!("User-Agent: {}", config.crawler.user_agent);

            // Create and run crawler
            let engine = CrawlEngine::new(config.crawler, options, &urls, &data_dir)?;

            engine.add_seeds(&urls).await?;

            // Handle Ctrl+C gracefully
            ctrlc::set_handler(move || {
                println!("\nStopping crawl...");
                std::process::exit(0);
            })?;

            let stats = engine.run().await?;

            println!("\n=== Crawl Complete ===");
            println!("Pages crawled: {}", stats.pages_crawled);
            println!("Pages pending: {}", stats.pages_pending);
            println!("Pages failed:  {}", stats.pages_failed);
            println!("Storage size:  {}", stats.human_readable_size());
        }

        Commands::Index { verbose } => {
            // Setup logging
            let level = if verbose { Level::DEBUG } else { Level::INFO };
            let subscriber = FmtSubscriber::builder()
                .with_max_level(level)
                .with_target(false)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            let config = Config::load()?;
            let data_dir = Config::data_dir();
            let crawl_db_path = Config::crawl_db_path();
            let index_db_path = Config::index_db_path();
            let raw_storage_path = Config::raw_storage_dir();

            info!("Data directory: {}", data_dir.display());
            info!("Ollama URL: {}", config.index.ollama_url);
            info!("Qdrant URL: {}", config.index.qdrant_url);

            // Check crawl database exists
            if !crawl_db_path.exists() {
                println!("No crawl database found. Run 'rhizome crawl' first.");
                return Ok(());
            }

            println!("Connecting to Ollama and Qdrant...");

            let engine = IndexEngine::new(config.index, &index_db_path, &raw_storage_path).await?;

            println!("Starting indexing...\n");

            let stats = engine.index_all(&crawl_db_path).await?;

            println!("\n=== Indexing Complete ===");
            println!("Pages indexed:   {}", stats.pages_indexed);
            println!("Chunks created:  {}", stats.chunks_created);
            println!("FTS documents:   {}", stats.fts_documents);
            println!("Vector points:   {}", stats.vector_points);
        }

        Commands::Search {
            query,
            limit,
            mode,
            verbose,
        } => {
            // Setup logging
            let level = if verbose { Level::DEBUG } else { Level::WARN };
            let subscriber = FmtSubscriber::builder()
                .with_max_level(level)
                .with_target(false)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            let config = Config::load()?;
            let index_db_path = Config::index_db_path();
            let raw_storage_path = Config::raw_storage_dir();

            // Check index database exists
            if !index_db_path.exists() {
                println!("No index database found. Run 'rhizome index' first.");
                return Ok(());
            }

            let engine = IndexEngine::new(config.index, &index_db_path, &raw_storage_path).await?;

            let search_mode: SearchMode = mode.into();
            let results = engine.search(&query, limit, search_mode).await?;

            if results.is_empty() {
                println!("No results found for: {}", query);
                return Ok(());
            }

            println!("Search results for: {}\n", query);

            for (i, result) in results.iter().enumerate() {
                println!("{}. {}", i + 1, result.title);
                println!("   URL: {}", result.url);
                println!("   Score: {:.4}", result.score);
                if let (Some(vr), Some(kr)) = (result.vector_rank, result.keyword_rank) {
                    println!("   Ranks: vector={}, keyword={}", vr, kr);
                } else if let Some(vr) = result.vector_rank {
                    println!("   Vector rank: {}", vr);
                } else if let Some(kr) = result.keyword_rank {
                    println!("   Keyword rank: {}", kr);
                }
                println!("   {}", result.snippet);
                println!();
            }
        }

        Commands::Serve { verbose } => {
            // Setup logging to stderr (stdout is used for MCP protocol)
            let level = if verbose { Level::DEBUG } else { Level::WARN };
            let subscriber = FmtSubscriber::builder()
                .with_max_level(level)
                .with_target(false)
                .with_writer(std::io::stderr)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            let config = Config::load()?;

            info!("Starting MCP server...");
            info!("Data directory: {}", Config::data_dir().display());

            let mut server = McpServer::new(config.index).await?;
            server.run().await?;
        }

        Commands::Stats => {
            let config = Config::load()?;
            let data_dir = Config::data_dir();

            println!("=== Rhizome Statistics ===\n");
            println!("Data directory: {}", data_dir.display());
            println!("Config file: {}", Config::config_path().display());

            // Check if database exists
            let db_path = Config::crawl_db_path();
            if db_path.exists() {
                let conn = rhizome::db::init_crawl_db(&db_path)?;
                let frontier = rhizome::crawler::Frontier::new(conn);
                let stats = frontier.get_stats()?;

                println!("\nURL Frontier:");
                println!("  Pending:     {}", stats.pending);
                println!("  In Progress: {}", stats.in_progress);
                println!("  Completed:   {}", stats.completed);
                println!("  Failed:      {}", stats.failed);
                println!("  Total:       {}", stats.total());
            } else {
                println!("\nNo crawl database found.");
            }

            // Check raw storage
            let storage_dir = Config::raw_storage_dir();
            if storage_dir.exists() {
                let storage = rhizome::crawler::ContentStorage::new(&storage_dir)?;
                let storage_stats = storage.get_stats()?;

                println!("\nRaw Storage:");
                println!("  Files: {}", storage_stats.file_count);
                println!("  Size:  {}", storage_stats.human_readable_size());
            } else {
                println!("\nNo raw storage found.");
            }

            println!("\nConfiguration:");
            println!("  User-Agent:  {}", config.crawler.user_agent);
            println!("  Rate Limit:  {} req/s", config.crawler.rate_limit);
            println!("  Max Depth:   {}", config.crawler.max_depth);
        }

        Commands::List { verbose } => {
            let index_db_path = Config::index_db_path();
            if !index_db_path.exists() {
                println!("No index database found. Run 'rhizome index' first.");
                return Ok(());
            }

            let conn = rusqlite::Connection::open(&index_db_path)?;
            let mut stmt = conn.prepare(
                "SELECT url, title, length(content), updated_at FROM pages ORDER BY updated_at DESC"
            )?;

            let rows: Vec<(String, String, i64, String)> = stmt
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .filter_map(|r| r.ok())
                .collect();

            if rows.is_empty() {
                println!("No pages indexed.");
                return Ok(());
            }

            println!("Indexed pages ({}):\n", rows.len());
            for (url, title, content_len, updated_at) in &rows {
                if verbose {
                    println!("  {}", url);
                    println!("    Title: {}", title);
                    println!("    Content: {} bytes", content_len);
                    println!("    Updated: {}", updated_at);
                    println!();
                } else {
                    println!("  {}", url);
                }
            }

            if !verbose {
                println!("\nUse --verbose for details.");
            }
        }

        Commands::Delete { url } => {
            let config = Config::load()?;
            let index_db_path = Config::index_db_path();

            if !index_db_path.exists() {
                println!("No index database found.");
                return Ok(());
            }

            let raw_storage_path = Config::raw_storage_dir();

            let engine = IndexEngine::new(config.index, &index_db_path, &raw_storage_path).await?;

            let fts_deleted = engine.delete_url(&url)?;
            engine.delete_url_vectors(&url).await?;

            if fts_deleted {
                println!("Deleted: {}", url);
            } else {
                println!("URL not found in index: {}", url);
            }
        }

        Commands::Reset { target } => {
            let config = Config::load()?;
            let index_db_path = Config::index_db_path();
            let crawl_db_path = Config::crawl_db_path();
            let raw_storage_path = Config::raw_storage_dir();

            match target {
                ResetTarget::All => {
                    println!("Removing all data...");

                    // Delete index database
                    if index_db_path.exists() {
                        std::fs::remove_file(&index_db_path)?;
                        println!("  Removed index database");
                    }

                    // Clear Qdrant collection
                    if let Ok(qdrant) =
                        rhizome::indexer::QdrantClient::new(&config.index.qdrant_url).await
                    {
                        if qdrant.check_health().await.unwrap_or(false) {
                            if let Err(e) = qdrant.delete_all_points().await {
                                println!("  Warning: could not clear vectors: {}", e);
                            } else {
                                println!("  Cleared vector index");
                            }
                        }
                    }

                    // Clear crawl database
                    if crawl_db_path.exists() {
                        let conn = rhizome::db::init_crawl_db(&crawl_db_path)?;
                        let frontier = rhizome::crawler::Frontier::new(conn);
                        let count = frontier.clear()?;
                        println!("  Removed {} URLs from crawl database", count);
                    }

                    // Delete raw storage
                    if raw_storage_path.exists() {
                        std::fs::remove_dir_all(&raw_storage_path)?;
                        println!("  Removed raw storage");
                    }

                    println!("Done. All data has been removed.");
                }

                ResetTarget::Domain { domain } => {
                    println!("Removing all data for {}...", domain);

                    // Delete from FTS index
                    if index_db_path.exists() {
                        let conn = rusqlite::Connection::open(&index_db_path)?;
                        let fts = rhizome::indexer::FtsIndex::new(conn)?;
                        let fts_count = fts.delete_by_domain(&domain)?;
                        println!("  Removed {} pages from index", fts_count);
                    }

                    // Delete from Qdrant
                    if let Ok(qdrant) =
                        rhizome::indexer::QdrantClient::new(&config.index.qdrant_url).await
                    {
                        if qdrant.check_health().await.unwrap_or(false) {
                            if let Err(e) = qdrant.delete_by_domain(&domain).await {
                                println!("  Warning: could not clear vectors: {}", e);
                            } else {
                                println!("  Cleared matching vectors");
                            }
                        }
                    }

                    // Delete from frontier
                    if crawl_db_path.exists() {
                        let conn = rhizome::db::init_crawl_db(&crawl_db_path)?;
                        let frontier = rhizome::crawler::Frontier::new(conn);
                        let count = frontier.delete_by_domain(&domain)?;
                        println!("  Removed {} URLs from crawl database", count);
                    }

                    println!("Done.");
                }

                ResetTarget::Index => {
                    println!("Removing indexed data (keeping crawl data)...");

                    // Delete index database
                    if index_db_path.exists() {
                        std::fs::remove_file(&index_db_path)?;
                        println!("  Removed index database");
                    }

                    // Clear Qdrant collection
                    if let Ok(qdrant) =
                        rhizome::indexer::QdrantClient::new(&config.index.qdrant_url).await
                    {
                        if qdrant.check_health().await.unwrap_or(false) {
                            if let Err(e) = qdrant.delete_all_points().await {
                                println!("  Warning: could not clear vectors: {}", e);
                            } else {
                                println!("  Cleared vector index");
                            }
                        }
                    }

                    println!("Done. Run 'rhizome index' to re-index from crawl data.");
                }
            }
        }

        Commands::Sync {
            url,
            depth,
            verbose,
        } => {
            let level = if verbose { Level::DEBUG } else { Level::INFO };
            let subscriber = FmtSubscriber::builder()
                .with_max_level(level)
                .with_target(false)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            let mut config = Config::load()?;
            config.crawler.max_depth = depth;

            let urls = vec![url.clone()];
            let data_dir = Config::data_dir();

            // Phase 1: Crawl
            info!("Crawling {}...", url);
            let options = CrawlOptions {
                max_depth: depth,
                domain_scope: DomainScope::SameDomain,
                respect_noindex: true,
            };

            let crawl_engine = CrawlEngine::new(config.crawler, options, &urls, &data_dir)?;
            crawl_engine.add_seeds(&urls).await?;

            ctrlc::set_handler(move || {
                println!("\nStopping...");
                std::process::exit(0);
            })?;

            let crawl_stats = crawl_engine.run().await?;
            println!("Crawled {} pages.", crawl_stats.pages_crawled);

            // Phase 2: Index
            info!("Indexing...");
            let index_db_path = Config::index_db_path();
            let crawl_db_path = Config::crawl_db_path();
            let raw_storage_path = Config::raw_storage_dir();

            let index_engine =
                IndexEngine::new(config.index, &index_db_path, &raw_storage_path).await?;

            let index_stats = index_engine.index_all(&crawl_db_path).await?;

            println!("\n=== Sync Complete ===");
            println!("Pages crawled:  {}", crawl_stats.pages_crawled);
            println!("Pages indexed:  {}", index_stats.pages_indexed);
            println!("Chunks created: {}", index_stats.chunks_created);
        }
    }

    Ok(())
}
