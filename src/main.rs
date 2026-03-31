use anyhow::{bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rhizome::config::Config;
use rhizome::crawler::{CrawlEngine, CrawlOptions, DomainScope};
use rhizome::indexer::{IndexEngine, SearchMode};
use rhizome::mcp::McpServer;
use rhizome::seedlist::SeedlistManager;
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
        urls: Vec<String>,

        /// Use a seed profile instead of inline URLs
        #[arg(long)]
        profile: Option<String>,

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

    /// Manage seed profiles for repeatable crawls
    Seed {
        #[command(subcommand)]
        action: SeedAction,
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

        /// Promote result URLs to a seed profile
        #[arg(long)]
        promote: Option<String>,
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

#[derive(Subcommand)]
enum SeedAction {
    /// Add seed URLs to a profile (creates profile if needed)
    Add {
        /// Profile name
        profile: String,
        /// URLs to add
        #[arg(required = true)]
        urls: Vec<String>,
    },
    /// Remove seed URLs from a profile
    Remove {
        /// Profile name
        profile: String,
        /// URLs to remove
        #[arg(required = true)]
        urls: Vec<String>,
    },
    /// List all profiles, or seeds in a specific profile
    List {
        /// Profile name (optional)
        profile: Option<String>,
    },
    /// Delete a profile and all its seeds
    DeleteProfile {
        /// Profile name
        profile: String,
    },
    /// Show or update profile settings
    Config {
        /// Profile name
        profile: String,
        /// Maximum crawl depth
        #[arg(long)]
        depth: Option<u32>,
        /// Domain scope
        #[arg(long, value_enum)]
        scope: Option<ScopeArg>,
        /// Requests per second rate limit
        #[arg(long)]
        rate_limit: Option<f64>,
        /// Maximum concurrent requests
        #[arg(long)]
        concurrency: Option<usize>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Crawl {
            urls,
            profile,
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

            // Resolve effective URLs and settings from profile or CLI args
            let (effective_urls, effective_depth, effective_scope, effective_rate_limit, effective_concurrency) =
                if let Some(ref profile_name) = profile {
                    let seeds_db_path = Config::seeds_db_path();
                    if !seeds_db_path.exists() {
                        bail!("No seeds database found. Run 'rhizome seed add' first.");
                    }
                    let conn = rhizome::db::init_seeds_db(&seeds_db_path)?;
                    let mgr = SeedlistManager::new(conn);
                    let (prof, seed_urls) = mgr
                        .get_profile_with_seeds(profile_name)?
                        .ok_or_else(|| anyhow::anyhow!("Profile '{}' not found", profile_name))?;
                    if seed_urls.is_empty() {
                        bail!("Profile '{}' has no seed URLs", profile_name);
                    }
                    let ds: DomainScope = prof.domain_scope()?;
                    (seed_urls, prof.depth, ds, prof.rate_limit, prof.concurrency)
                } else if urls.is_empty() {
                    bail!("Provide seed URLs or use --profile <name>");
                } else {
                    (urls, depth, scope.into(), rate_limit, concurrency)
                };

            // Override config with effective settings
            config.crawler.max_depth = effective_depth;
            config.crawler.rate_limit = effective_rate_limit;
            if let Some(ua) = user_agent {
                config.crawler.user_agent = ua;
            }
            config.crawler.max_concurrent = effective_concurrency;

            let options = CrawlOptions {
                max_depth: effective_depth,
                domain_scope: effective_scope,
                respect_noindex: !ignore_noindex,
            };

            let data_dir = Config::data_dir();
            info!("Data directory: {}", data_dir.display());
            info!("User-Agent: {}", config.crawler.user_agent);

            // Create and run crawler
            let engine = CrawlEngine::new(config.crawler, options, &effective_urls, &data_dir)?;

            engine.add_seeds(&effective_urls).await?;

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

            // Build graph layers
            println!("\nBuilding graph layers...");
            match engine.compute_pagerank() {
                Ok(n) => println!("PageRank computed for {} pages", n),
                Err(e) => eprintln!("Warning: PageRank computation failed: {}", e),
            }

            match engine.build_similarity_graph().await {
                Ok(n) if n > 0 => println!("Similarity graph: {} edges created", n),
                Ok(_) => println!("Similarity graph: skipped (no local vectors)"),
                Err(e) => eprintln!("Warning: Similarity graph build failed: {}", e),
            }
        }

        Commands::Search {
            query,
            limit,
            mode,
            verbose,
            promote,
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
                if verbose {
                    println!("   Quality: {:.2}", result.quality_score);
                    if result.content_simhash != 0 {
                        println!("   SimHash: {:016x}", result.content_simhash);
                    }
                }
                println!("   {}", result.snippet);
                println!();
            }

            if let Some(ref profile_name) = promote {
                let source_urls: Vec<String> = results.iter().map(|r| r.url.clone()).collect();
                let seeds_db_path = Config::seeds_db_path();
                let conn = rhizome::db::init_seeds_db(&seeds_db_path)?;
                let mgr = SeedlistManager::new(conn);
                let count = mgr.add_seeds(profile_name, &source_urls)?;
                println!("Promoted {} URL(s) to seed profile '{}'", count, profile_name);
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

        Commands::Seed { action } => {
            let seeds_db_path = Config::seeds_db_path();
            let conn = rhizome::db::init_seeds_db(&seeds_db_path)?;
            let mgr = SeedlistManager::new(conn);

            match action {
                SeedAction::Add { profile, urls } => {
                    let count = mgr.add_seeds(&profile, &urls)?;
                    println!("Added {} URL(s) to profile '{}'", count, profile);
                }
                SeedAction::Remove { profile, urls } => {
                    let count = mgr.remove_seeds(&profile, &urls)?;
                    println!("Removed {} URL(s) from profile '{}'", count, profile);
                }
                SeedAction::List { profile } => {
                    if let Some(name) = profile {
                        let seeds = mgr.list_seeds(&name)?;
                        if seeds.is_empty() {
                            println!("No seeds in profile '{}'", name);
                        } else {
                            println!("Seeds in profile '{}' ({}):\n", name, seeds.len());
                            for seed in &seeds {
                                println!("  {}", seed.url);
                            }
                        }
                    } else {
                        let profiles = mgr.list_profiles()?;
                        if profiles.is_empty() {
                            println!("No profiles found.");
                        } else {
                            println!("Profiles:\n");
                            for p in &profiles {
                                println!("  {} (depth={}, scope={}, rate_limit={}, concurrency={})",
                                    p.name, p.depth, p.scope, p.rate_limit, p.concurrency);
                            }
                        }
                    }
                }
                SeedAction::DeleteProfile { profile } => {
                    if mgr.delete_profile(&profile)? {
                        println!("Deleted profile '{}'", profile);
                    } else {
                        println!("Profile '{}' not found", profile);
                    }
                }
                SeedAction::Config {
                    profile,
                    depth,
                    scope,
                    rate_limit,
                    concurrency,
                } => {
                    let scope_str = scope.map(|s| match s {
                        ScopeArg::SameHost => "same-host",
                        ScopeArg::SameDomain => "same-domain",
                        ScopeArg::Any => "any",
                    });

                    // If no flags provided, show current config
                    if depth.is_none() && scope_str.is_none() && rate_limit.is_none() && concurrency.is_none() {
                        match mgr.get_profile(&profile)? {
                            Some(p) => {
                                println!("Profile '{}' settings:\n", p.name);
                                println!("  depth:       {}", p.depth);
                                println!("  scope:       {}", p.scope);
                                println!("  rate_limit:  {}", p.rate_limit);
                                println!("  concurrency: {}", p.concurrency);
                                println!("  created_at:  {}", p.created_at);
                                println!("  updated_at:  {}", p.updated_at);
                            }
                            None => println!("Profile '{}' not found", profile),
                        }
                    } else if mgr.update_profile_config(&profile, depth, scope_str, rate_limit, concurrency)? {
                        println!("Updated profile '{}'", profile);
                    } else {
                        println!("Profile '{}' not found", profile);
                    }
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

            // Build graph layers
            match index_engine.compute_pagerank() {
                Ok(n) => println!("PageRank computed for {} pages", n),
                Err(e) => eprintln!("Warning: PageRank computation failed: {}", e),
            }

            match index_engine.build_similarity_graph().await {
                Ok(n) if n > 0 => println!("Similarity graph: {} edges created", n),
                Ok(_) => {},
                Err(e) => eprintln!("Warning: Similarity graph build failed: {}", e),
            }
        }
    }

    Ok(())
}
