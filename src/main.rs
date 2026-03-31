use anyhow::{bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rhizome::config::Config;
use rhizome::crawler::{CrawlEngine, CrawlOptions, DomainScope};
use rhizome::indexer::{HybridSearchResult, IndexEngine, SearchMode};
use rhizome::mcp::McpServer;
use rhizome::seedlist::SeedlistManager;
use tracing::{info, warn, Level};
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

        /// Embed all pages (skip triage, disable quality gate)
        #[arg(long)]
        full: bool,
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

        /// Include a named remote index in search
        #[arg(long = "include")]
        include_remotes: Vec<String>,

        /// Include all imported remote indexes in search
        #[arg(long)]
        include_all: bool,
    },

    /// Export a subset of the index to a portable file
    Export {
        /// Seed profile to export (exports pages matching the profile's domains)
        #[arg(long)]
        profile: Option<String>,

        /// Export pages matching these domains
        #[arg(long)]
        domain: Vec<String>,

        /// Output file path
        #[arg(short, long)]
        output: String,

        /// Node name to embed in the export metadata
        #[arg(long, default_value = "")]
        node_name: String,
    },

    /// Import a remote index for cross-index search
    Import {
        /// Path to the index file to import
        path: String,

        /// Name for this remote index
        #[arg(short, long)]
        name: String,
    },

    /// Manage imported remote indexes
    Remotes {
        #[command(subcommand)]
        action: RemotesAction,
    },

    /// Run MCP server for AI assistant integration
    Serve {
        /// Enable verbose output (logged to stderr)
        #[arg(short, long)]
        verbose: bool,

        /// Also start HTTP search endpoint for peer queries
        #[arg(long)]
        http: bool,

        /// HTTP port (default: 7890, or from config)
        #[arg(long)]
        port: Option<u16>,

        /// Start the Hypha P2P node for authenticated peer search
        #[arg(long)]
        hypha: bool,

        /// Hypha listen port (default: 4433, or from config)
        #[arg(long)]
        hypha_port: Option<u16>,
    },

    /// Manage peer nodes for cooperative search
    Peers {
        #[command(subcommand)]
        action: PeersAction,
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

    /// Evaluate search quality against a golden set
    Eval {
        /// Save current scores as baseline
        #[arg(long)]
        save_baseline: bool,

        /// Show full ranked lists per query
        #[arg(short, long)]
        verbose: bool,

        /// Path to queries file
        #[arg(long, default_value = "eval/queries.txt")]
        queries: String,

        /// Path to qrels file
        #[arg(long, default_value = "eval/qrels.txt")]
        qrels: String,

        /// Path to baseline file
        #[arg(long, default_value = "eval/baseline.json")]
        baseline: String,
    },

    /// Evaluate triage classification accuracy against a golden set
    EvalTriage {
        /// Save current scores as baseline
        #[arg(long)]
        save_baseline: bool,

        /// Show per-example results
        #[arg(short, long)]
        verbose: bool,

        /// Path to golden set file
        #[arg(long, default_value = "eval/triage_golden.txt")]
        golden_set: String,

        /// Path to baseline file
        #[arg(long, default_value = "eval/triage_baseline.json")]
        baseline: String,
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
enum RemotesAction {
    /// List all imported remote indexes
    List,
    /// Remove an imported remote index
    Remove {
        /// Name of the remote to remove
        name: String,
    },
}

#[derive(Subcommand)]
enum PeersAction {
    /// List configured peers (both legacy HTTP and Hypha)
    List,
    /// Add a legacy HTTP peer
    Add {
        /// Peer name
        name: String,
        /// Peer URL (e.g., http://friend.local:7890)
        url: String,
    },
    /// Remove a legacy HTTP peer
    Remove {
        /// Peer name
        name: String,
    },
    /// Create a Hypha invite link for a new peer
    Invite {
        /// Comma-separated scopes to grant (default: search)
        #[arg(long, default_value = "search")]
        scopes: String,
        /// Max peers that can claim this invite
        #[arg(long, default_value = "1")]
        max_claims: u32,
        /// Expiry in hours
        #[arg(long, default_value = "24")]
        expires_hours: u64,
        /// Connection hint (address:port)
        #[arg(long)]
        hint: Option<String>,
    },
    /// Claim a Hypha invite link from another Rhizome node
    Claim {
        /// The hypha:// invite link
        link: String,
    },
    /// Revoke a previously issued Hypha invite
    Revoke {
        /// Token ID (hex) to revoke
        token_id: String,
    },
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

        Commands::Index { verbose, full } => {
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

            // Check crawl database exists
            if !crawl_db_path.exists() {
                println!("No crawl database found. Run 'rhizome crawl' first.");
                return Ok(());
            }

            println!("Connecting to Ollama...");

            let mut index_config = config.index;
            if full {
                index_config.enable_triage = false;
                index_config.min_quality_for_embedding = 0.0;
                index_config.min_content_length_for_embedding = 0;
            }

            let engine =
                IndexEngine::new(index_config, &index_db_path, &raw_storage_path).await?;

            println!("Starting indexing...\n");

            let stats = engine.index_all(&crawl_db_path).await?;

            println!("\n=== Indexing Complete ===");
            println!("Pages processed:         {}", stats.pages_indexed);
            println!("  Embedded (FTS+vector): {}", stats.pages_embedded);
            println!("  FTS only:              {}", stats.fts_documents - stats.pages_embedded);
            println!("  Skipped (heuristic):   {}", stats.skipped_heuristic);
            println!("  Skipped (dross):       {}", stats.skipped_dross);
            println!("Chunks created:          {}", stats.chunks_created);
            println!("Vector points:           {}", stats.vector_points);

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
            include_remotes,
            include_all,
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

            let engine = IndexEngine::new(config.index.clone(), &index_db_path, &raw_storage_path).await?;

            let search_mode: SearchMode = mode.into();

            // Resolve remote indexes to include
            let use_remotes = !include_remotes.is_empty() || include_all;
            let results = if use_remotes {
                let remotes_dir = Config::remotes_dir();
                let mgr = rhizome::indexer::import::RemotesManager::new(&remotes_dir)?;
                let all_remotes = mgr.list()?;

                let selected: Vec<_> = if include_all {
                    all_remotes
                } else {
                    all_remotes
                        .into_iter()
                        .filter(|r| include_remotes.contains(&r.name))
                        .collect()
                };

                if selected.is_empty() && !include_all {
                    println!("Warning: no matching remote indexes found");
                }

                let paths: Vec<_> = selected.iter().map(|r| r.path.clone()).collect();
                let models: Vec<_> = selected.iter().map(|r| r.embedding_model.clone()).collect();

                engine
                    .search_with_remotes(&query, limit, search_mode, &paths, &models)
                    .await?
            } else {
                engine.search(&query, limit, search_mode).await?
            };

            // Query peers (both legacy HTTP and Hypha)
            let mode_str = match search_mode {
                SearchMode::Semantic => "semantic",
                SearchMode::Keyword => "keyword",
                _ => "hybrid",
            };

            let mut peer_results: Vec<Vec<HybridSearchResult>> = Vec::new();

            // Legacy HTTP peers
            if !config.server.peers.is_empty() {
                let peer_client = rhizome::http::peer::PeerClient::new();
                let peer_urls: Vec<String> = config.server.peers.iter().map(|p| p.url.clone()).collect();
                let http_results = peer_client.search_peers(&peer_urls, &query, limit, mode_str).await;
                peer_results.extend(http_results);
            }

            // Hypha P2P peers
            if let Ok(bridge) = rhizome::hypha_bridge::HyphaBridge::open_client() {
                if bridge.has_peers() {
                    let hypha_results = bridge.search_peers(&query, limit, mode_str).await;
                    peer_results.extend(hypha_results);
                }
            }

            // Fuse local + peer results
            let results = if !peer_results.is_empty() {
                let mut all_sets = vec![results];
                all_sets.extend(peer_results);
                rhizome::indexer::engine::fuse_multi_source_results(all_sets, limit)
            } else {
                results
            };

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

        Commands::Export {
            profile,
            domain,
            output,
            node_name,
        } => {
            let level = Level::INFO;
            let subscriber = FmtSubscriber::builder()
                .with_max_level(level)
                .with_target(false)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            let config = Config::load()?;
            let index_db_path = Config::index_db_path();

            if !index_db_path.exists() {
                println!("No index database found. Run 'rhizome index' first.");
                return Ok(());
            }

            // Resolve domains to export
            let mut domains = domain;
            if let Some(ref profile_name) = profile {
                let seeds_db_path = Config::seeds_db_path();
                if !seeds_db_path.exists() {
                    bail!("No seeds database found.");
                }
                let conn = rhizome::db::init_seeds_db(&seeds_db_path)?;
                let mgr = SeedlistManager::new(conn);
                let seeds = mgr.list_seeds(profile_name)?;
                if seeds.is_empty() {
                    bail!("Profile '{}' has no seed URLs", profile_name);
                }
                let urls: Vec<String> = seeds.iter().map(|s| s.url.clone()).collect();
                let profile_domains = rhizome::indexer::export::domains_from_urls(&urls);
                domains.extend(profile_domains);
            }

            if domains.is_empty() {
                bail!("Specify --profile or --domain to select pages to export");
            }

            let output_path = std::path::Path::new(&output);
            let stats = rhizome::indexer::export::export_index(
                &index_db_path,
                output_path,
                &domains,
                &node_name,
                &config.index.embedding_model,
                768, // nomic-embed-text dimension
            )?;

            println!("\n=== Export Complete ===");
            println!("Pages:   {}", stats.pages);
            println!("Chunks:  {}", stats.chunks);
            println!("Vectors: {}", stats.vectors);
            println!("Output:  {}", output);
        }

        Commands::Import { path, name } => {
            let config = Config::load()?;
            let remotes_dir = Config::remotes_dir();
            let mgr = rhizome::indexer::import::RemotesManager::new(&remotes_dir)?;

            let source_path = std::path::Path::new(&path);
            let remote = mgr.import(source_path, &name, &config.index.embedding_model)?;

            println!("Imported remote '{}' ({} pages)", remote.name, remote.page_count);
            if !remote.node_name.is_empty() {
                println!("  Source node: {}", remote.node_name);
            }
            println!("  Embedding model: {}", remote.embedding_model);
            println!("  Stored at: {}", remote.path.display());
        }

        Commands::Remotes { action } => {
            let remotes_dir = Config::remotes_dir();
            let mgr = rhizome::indexer::import::RemotesManager::new(&remotes_dir)?;

            match action {
                RemotesAction::List => {
                    let remotes = mgr.list()?;
                    if remotes.is_empty() {
                        println!("No remote indexes imported.");
                        println!("Use 'rhizome import <file> --name <name>' to add one.");
                    } else {
                        println!("Remote indexes ({}):\n", remotes.len());
                        for r in &remotes {
                            println!("  {} ({} pages)", r.name, r.page_count);
                            if !r.node_name.is_empty() {
                                println!("    Node: {}", r.node_name);
                            }
                            println!("    Model: {}", r.embedding_model);
                            println!("    Imported: {}", r.imported_at);
                            println!();
                        }
                    }
                }
                RemotesAction::Remove { name } => {
                    if mgr.remove(&name)? {
                        println!("Removed remote '{}'", name);
                    } else {
                        println!("Remote '{}' not found", name);
                    }
                }
            }
        }

        Commands::Serve { verbose, http, port, hypha, hypha_port } => {
            // Setup logging to stderr (stdout is used for MCP protocol)
            let level = if verbose { Level::DEBUG } else { Level::WARN };
            let subscriber = FmtSubscriber::builder()
                .with_max_level(level)
                .with_target(false)
                .with_writer(std::io::stderr)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            let config = Config::load()?;

            info!("Data directory: {}", Config::data_dir().display());

            if http || hypha {
                let node_name = if config.server.node_name.is_empty() {
                    hostname::get()
                        .ok()
                        .and_then(|h| h.into_string().ok())
                        .unwrap_or_else(|| "rhizome".to_string())
                } else {
                    config.server.node_name.clone()
                };

                // Initialize search engine (shared between HTTP and Hypha)
                let index_db_path = Config::index_db_path();
                let raw_storage_path = Config::raw_storage_dir();
                let engine = match IndexEngine::new(
                    config.index.clone(),
                    &index_db_path,
                    &raw_storage_path,
                )
                .await
                {
                    Ok(e) => {
                        info!("Search engine initialized");
                        Some(e)
                    }
                    Err(e) => {
                        info!("Search engine unavailable ({}), starting without it", e);
                        None
                    }
                };


                // Spawn engine handle once, share between HTTP and Hypha
                let engine_handle = engine.map(rhizome::http::server::EngineHandle::spawn);

                // Start Hypha P2P node if requested
                let _hypha_bridge = if hypha {
                    let hp = hypha_port.unwrap_or(config.server.hypha_port);
                    if let Some(ref handle) = engine_handle {
                        match rhizome::hypha_bridge::HyphaBridge::start_serving(
                            handle.clone(),
                            hp,
                            node_name.clone(),
                        ).await {
                            Ok(bridge) => {
                                info!("Hypha P2P node started on port {}", hp);
                                Some(bridge)
                            }
                            Err(e) => {
                                warn!("Failed to start Hypha node: {}", e);
                                None
                            }
                        }
                    } else {
                        warn!("Cannot start Hypha without a search engine");
                        None
                    }
                } else {
                    None
                };

                if http {
                    // HTTP server blocks until shutdown
                    let http_port = port.unwrap_or(config.server.http_port);
                    info!("Starting HTTP search server on port {}...", http_port);
                    rhizome::http::server::start_server_with_handle(
                        engine_handle,
                        config.index,
                        node_name,
                        http_port,
                    )
                    .await?;
                } else {
                    // Hypha only — keep running until Ctrl+C
                    info!("Hypha P2P node running. Press Ctrl+C to stop.");
                    tokio::signal::ctrl_c().await?;
                }
            } else {
                info!("Starting MCP server...");
                let mut server = McpServer::new(config.index).await?;
                server.run().await?;
            }
        }

        Commands::Peers { action } => {
            let config = Config::load()?;
            match action {
                PeersAction::List => {
                    let has_http = !config.server.peers.is_empty();
                    if has_http {
                        println!("HTTP peers:");
                        for p in &config.server.peers {
                            println!("  {} -> {}", p.name, p.url);
                        }
                    }

                    let bridge = rhizome::hypha_bridge::HyphaBridge::open_client();
                    match bridge {
                        Ok(b) => match b.list_peers() {
                            Ok(peers) if !peers.is_empty() => {
                                if has_http { println!(); }
                                println!("Hypha peers:");
                                for p in &peers {
                                    let seen = p.last_seen
                                        .map(|t| t.to_string())
                                        .unwrap_or_else(|| "never".into());
                                    println!("  {} @ {} (last seen: {})", p.pubkey_hex, p.last_addr, seen);
                                }
                            }
                            Ok(_) => {
                                if !has_http {
                                    println!("No peers configured.");
                                    println!("Use 'rhizome peers invite' to create an invite link.");
                                }
                            }
                            Err(_) => {
                                if !has_http {
                                    println!("No peers configured.");
                                }
                            }
                        },
                        Err(_) => {
                            if !has_http {
                                println!("No peers configured.");
                            }
                        }
                    }
                }
                PeersAction::Add { name, url } => {
                    let config_path = Config::config_path();
                    let mut config = Config::load()?;

                    if config.server.peers.iter().any(|p| p.name == name) {
                        bail!("Peer '{}' already exists", name);
                    }

                    config.server.peers.push(rhizome::config::PeerConfig {
                        name: name.clone(),
                        url: url.clone(),
                    });

                    if let Some(parent) = config_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let toml_str = toml::to_string_pretty(&config)?;
                    std::fs::write(&config_path, toml_str)?;
                    println!("Added peer '{}' -> {}", name, url);
                }
                PeersAction::Remove { name } => {
                    let config_path = Config::config_path();
                    let mut config = Config::load()?;

                    let before = config.server.peers.len();
                    config.server.peers.retain(|p| p.name != name);

                    if config.server.peers.len() == before {
                        println!("Peer '{}' not found", name);
                    } else {
                        let toml_str = toml::to_string_pretty(&config)?;
                        std::fs::write(&config_path, toml_str)?;
                        println!("Removed peer '{}'", name);
                    }
                }
                PeersAction::Invite { scopes, max_claims, expires_hours, hint } => {
                    let bridge = rhizome::hypha_bridge::HyphaBridge::open_client()?;
                    let hints = match hint {
                        Some(h) => vec![h],
                        None => vec![format!("0.0.0.0:{}", config.server.hypha_port)],
                    };
                    let scopes: Vec<String> = scopes.split(',').map(|s| s.trim().to_string()).collect();
                    let token = bridge.create_invite(scopes.clone(), max_claims, expires_hours, hints)?;
                    let link = token.to_link()?;
                    println!("Invite created.");
                    println!("Scopes: {:?}", scopes);
                    println!("Max claims: {}", max_claims);
                    println!("Expires in: {} hours", expires_hours);
                    println!("\nShare this link with your peer:\n\n  {}\n", link);
                }
                PeersAction::Claim { link } => {
                    let bridge = rhizome::hypha_bridge::HyphaBridge::open_client()?;
                    bridge.claim_invite(&link).await?;
                    println!("Invite claimed. Peer added.");
                }
                PeersAction::Revoke { token_id } => {
                    let bridge = rhizome::hypha_bridge::HyphaBridge::open_client()?;
                    let bytes: Vec<u8> = (0..token_id.len())
                        .step_by(2)
                        .map(|i| u8::from_str_radix(&token_id[i..i + 2], 16))
                        .collect::<Result<_, _>>()?;
                    bridge.revoke(&bytes)?;
                    println!("Token {} revoked.", token_id);
                }
            }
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

            // Check index database
            let index_db_path = Config::index_db_path();
            if index_db_path.exists() {
                let raw_storage_path = Config::raw_storage_dir();
                let engine =
                    IndexEngine::new(config.index.clone(), &index_db_path, &raw_storage_path)
                        .await?;
                let fts_stats = engine.get_fts_stats()?;

                println!("\nIndex (FTS):");
                println!("  Documents:      {}", fts_stats.document_count);
                println!(
                    "  Content size:   {:.1} MB",
                    fts_stats.total_content_length as f64 / 1_048_576.0
                );

                match engine.get_vec_stats() {
                    Ok(vec_stats) => {
                        println!("\nIndex (Vectors):");
                        println!("  Chunk vectors:  {}", vec_stats.chunk_count);
                    }
                    Err(e) => {
                        println!("\nIndex (Vectors): error: {}", e);
                    }
                }
            } else {
                println!("\nNo index database found.");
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
            engine.delete_url_vectors(&url)?;

            if fts_deleted {
                println!("Deleted: {}", url);
            } else {
                println!("URL not found in index: {}", url);
            }
        }

        Commands::Reset { target } => {
            let index_db_path = Config::index_db_path();
            let crawl_db_path = Config::crawl_db_path();
            let raw_storage_path = Config::raw_storage_dir();

            match target {
                ResetTarget::All => {
                    println!("Removing all data...");

                    // Delete index database (contains FTS + vectors)
                    if index_db_path.exists() {
                        std::fs::remove_file(&index_db_path)?;
                        println!("  Removed index database (FTS + vectors)");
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

                    // Delete from FTS index and vectors
                    if index_db_path.exists() {
                        rhizome::indexer::register_sqlite_vec();
                        let conn = rusqlite::Connection::open(&index_db_path)?;
                        let fts = rhizome::indexer::FtsIndex::new(conn)?;
                        let fts_count = fts.delete_by_domain(&domain)?;
                        println!("  Removed {} pages from FTS index", fts_count);

                        let vec_store = rhizome::indexer::VecStore::new(fts.conn())?;
                        vec_store.delete_by_domain(&domain)?;
                        println!("  Cleared matching vectors");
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

                    // Delete index database (contains FTS + vectors)
                    if index_db_path.exists() {
                        std::fs::remove_file(&index_db_path)?;
                        println!("  Removed index database (FTS + vectors)");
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

        Commands::Eval {
            save_baseline,
            verbose,
            queries,
            qrels,
            baseline,
        } => {
            let config = Config::load()?;
            let index_db_path = Config::index_db_path();
            let raw_storage_path = Config::raw_storage_dir();

            let engine =
                IndexEngine::new(config.index, &index_db_path, &raw_storage_path).await?;

            let queries_path = std::path::Path::new(&queries);
            let qrels_path = std::path::Path::new(&qrels);
            let baseline_path = std::path::Path::new(&baseline);

            if !queries_path.exists() {
                bail!("Queries file not found: {}", queries);
            }
            if !qrels_path.exists() {
                bail!("Qrels file not found: {}", qrels);
            }

            let eval_queries = rhizome::eval::load_queries(queries_path)?;
            let eval_qrels = rhizome::eval::load_qrels(qrels_path)?;

            let result =
                rhizome::eval::run_eval(&engine, &eval_queries, &eval_qrels, verbose).await?;

            rhizome::eval::compare_baseline(&result, baseline_path)?;

            if save_baseline {
                rhizome::eval::save_baseline(&result, baseline_path)?;
            }
        }

        Commands::EvalTriage {
            save_baseline,
            verbose,
            golden_set,
            baseline,
        } => {
            let config = Config::load()?;

            let golden_path = std::path::Path::new(&golden_set);
            let baseline_path = std::path::Path::new(&baseline);

            if !golden_path.exists() {
                bail!("Golden set file not found: {}", golden_set);
            }

            let examples = rhizome::eval::triage::load_golden_set(golden_path)?;
            let ollama =
                rhizome::indexer::ollama::OllamaClient::new(&config.index.ollama_url, &config.index.embedding_model);

            let result = rhizome::eval::triage::run_triage_eval(
                &ollama,
                &config.index.triage_model,
                &examples,
                verbose,
            )
            .await?;

            rhizome::eval::triage::compare_baseline(&result, baseline_path)?;

            if save_baseline {
                rhizome::eval::triage::save_baseline(&result, baseline_path)?;
            }
        }
    }

    Ok(())
}
