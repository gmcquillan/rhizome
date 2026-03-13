use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use rhizome::config::Config;
use rhizome::crawler::{CrawlEngine, CrawlOptions, DomainScope};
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
    },

    /// Process crawled pages into searchable index (not yet implemented)
    Index,

    /// Query the index (not yet implemented)
    Search {
        /// Search query
        query: String,

        /// Number of results to return
        #[arg(short, long, default_value = "10")]
        limit: usize,
    },

    /// Run MCP server for AI assistant integration (not yet implemented)
    Serve,

    /// Show crawl statistics
    Stats,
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

        Commands::Index => {
            println!("Index command not yet implemented (Phase 2)");
        }

        Commands::Search { query, limit } => {
            println!("Search command not yet implemented (Phase 2)");
            println!("Query: {}", query);
            println!("Limit: {}", limit);
        }

        Commands::Serve => {
            println!("Serve command not yet implemented (Phase 3)");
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
    }

    Ok(())
}
