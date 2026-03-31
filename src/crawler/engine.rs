use crate::config::CrawlerConfig;
use crate::crawler::{
    ContentStorage, Frontier, HttpClient, LinkExtractor, RateLimiter, RobotsCache,
};
use crate::db::init_crawl_db;
use anyhow::Result;
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tracing::{debug, error, info, warn};
use url::Url;

use super::http_client::HttpError;
use super::link_extractor::DomainScope;

#[derive(Debug, Clone)]
pub struct CrawlOptions {
    pub max_depth: u32,
    pub domain_scope: DomainScope,
    pub respect_noindex: bool,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        Self {
            max_depth: 3,
            domain_scope: DomainScope::SameDomain,
            respect_noindex: true,
        }
    }
}

pub struct CrawlEngine {
    http_client: HttpClient,
    frontier: Arc<Frontier>,
    robots_cache: RobotsCache,
    rate_limiter: RateLimiter,
    storage: ContentStorage,
    link_extractor: LinkExtractor,
    options: CrawlOptions,
    config: CrawlerConfig,
    running: Arc<AtomicBool>,
    pages_crawled: Arc<AtomicUsize>,
}

impl CrawlEngine {
    pub fn new(
        config: CrawlerConfig,
        options: CrawlOptions,
        seed_urls: &[String],
        data_dir: &Path,
    ) -> Result<Self> {
        let http_client = HttpClient::new(&config.user_agent, config.timeout_secs)?;
        let db_path = data_dir.join("crawl.db");
        let conn = init_crawl_db(&db_path)?;
        let frontier = Arc::new(Frontier::new(conn));
        let robots_cache = RobotsCache::new(24);
        let rate_limiter = RateLimiter::new(config.rate_limit);
        let storage = ContentStorage::new(&data_dir.join("raw"))?;
        let link_extractor = LinkExtractor::new(options.domain_scope, seed_urls);

        Ok(Self {
            http_client,
            frontier,
            robots_cache,
            rate_limiter,
            storage,
            link_extractor,
            options,
            config,
            running: Arc::new(AtomicBool::new(false)),
            pages_crawled: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub async fn add_seeds(&self, urls: &[String]) -> Result<usize> {
        let mut added = 0;
        for url in urls {
            if self.frontier.add_url(url, 0)? {
                added += 1;
                info!("Added seed URL: {}", url);
            }
        }
        Ok(added)
    }

    pub async fn run(&self) -> Result<CrawlStats> {
        self.running.store(true, Ordering::SeqCst);
        self.pages_crawled.store(0, Ordering::SeqCst);

        // Reset any URLs that were left in_progress from previous run
        let reset = self.frontier.reset_in_progress()?;
        if reset > 0 {
            info!("Reset {} URLs from previous interrupted crawl", reset);
        }

        let max_concurrent = self.config.max_concurrent.max(1);
        info!(
            "Starting crawl with rate limit: {} req/s, concurrency: {}",
            self.config.rate_limit, max_concurrent
        );

        let mut active_tasks = futures::stream::FuturesUnordered::new();
        let mut warned_unhealthy: HashSet<String> = HashSet::new();

        loop {
            if !self.running.load(Ordering::SeqCst) {
                break;
            }

            // Collect unhealthy domains to skip this iteration
            let mut skip_domains: HashSet<String> = HashSet::new();

            // Fill worker slots from frontier
            while active_tasks.len() < max_concurrent {
                match self.frontier.get_next_url_excluding(&skip_domains)? {
                    Some(url_state) => {
                        // Check if this domain is unhealthy
                        if self.rate_limiter.is_unhealthy(&url_state.domain) {
                            if warned_unhealthy.insert(url_state.domain.clone()) {
                                let (errors, total) =
                                    self.rate_limiter.domain_error_stats(&url_state.domain);
                                warn!(
                                    "Skipping domain {}: {}% server error rate ({}/{} requests)",
                                    url_state.domain,
                                    errors * 100 / total,
                                    errors,
                                    total
                                );
                            }
                            skip_domains.insert(url_state.domain.clone());
                            continue;
                        }

                        self.frontier.mark_in_progress(url_state.id)?;
                        let url = url_state.url.clone();
                        let id = url_state.id;
                        let depth = url_state.depth;

                        active_tasks.push(async move {
                            let result = self.crawl_url(&url, id, depth).await;
                            (url, result)
                        });
                    }
                    None => break,
                }
            }

            if active_tasks.is_empty() {
                debug!("No more URLs in frontier and no active workers");
                break;
            }

            // Wait for at least one task to complete
            use futures::StreamExt;
            if let Some((url, Err(e))) = active_tasks.next().await {
                warn!("Failed to crawl {}: {}", url, e);
            }
        }

        // Wait for remaining tasks
        use futures::StreamExt;
        while let Some((url, result)) = active_tasks.next().await {
            if let Err(e) = result {
                warn!("Failed to crawl {}: {}", url, e);
            }
        }

        let stats = self.frontier.get_stats()?;
        let storage_stats = self.storage.get_stats()?;

        Ok(CrawlStats {
            pages_crawled: self.pages_crawled.load(Ordering::SeqCst),
            pages_pending: stats.pending,
            pages_failed: stats.failed,
            storage_size: storage_stats.total_size,
        })
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn pages_crawled(&self) -> usize {
        self.pages_crawled.load(Ordering::SeqCst)
    }

    async fn crawl_url(&self, url: &str, id: i64, depth: u32) -> Result<()> {
        let parsed = Url::parse(url)?;
        let domain = parsed.host_str().unwrap_or("");

        // Check robots.txt
        if !self.check_robots_allowed(&parsed).await? {
            info!("Blocked by robots.txt: {}", url);
            self.frontier
                .mark_failed(id, "Blocked by robots.txt", None)?;
            return Ok(());
        }

        // Apply rate limiting
        self.rate_limiter.wait_for_domain(domain).await;

        // Fetch the page
        debug!("Fetching: {}", url);
        self.rate_limiter.record_request(domain);
        let result = self.http_client.fetch(url).await;

        match result {
            Ok(fetch_result) => {
                self.rate_limiter.record_success(domain);

                // Check if it's HTML
                let is_html = fetch_result
                    .content_type
                    .as_ref()
                    .map(|ct| ct.contains("text/html"))
                    .unwrap_or(false);

                if !is_html {
                    debug!("Skipping non-HTML content: {}", url);
                    self.frontier.mark_completed(id, "", fetch_result.status)?;
                    return Ok(());
                }

                // Check for noindex directive
                if self.options.respect_noindex
                    && self.link_extractor.has_noindex(&fetch_result.body)
                {
                    info!("Respecting noindex directive: {}", url);
                    self.frontier.mark_failed(
                        id,
                        "noindex directive",
                        Some(fetch_result.status),
                    )?;
                    return Ok(());
                }

                // Store content
                let content_hash = self.storage.store(&fetch_result.body)?;
                self.frontier
                    .mark_completed(id, &content_hash, fetch_result.status)?;
                self.pages_crawled.fetch_add(1, Ordering::SeqCst);

                info!(
                    "Crawled: {} ({} bytes, hash: {}...)",
                    url,
                    fetch_result.body.len(),
                    &content_hash[..8]
                );

                // Extract and queue links if within depth limit
                if depth < self.options.max_depth {
                    let links = self
                        .link_extractor
                        .extract_links(&fetch_result.body, &fetch_result.final_url);
                    let new_urls: Vec<String> = links
                        .into_iter()
                        .filter(|link| !self.frontier.url_exists(link).unwrap_or(true))
                        .collect();

                    if !new_urls.is_empty() {
                        let added = self.frontier.add_urls(&new_urls, depth + 1)?;
                        debug!(
                            "Added {} new URLs from {} (depth {})",
                            added,
                            url,
                            depth + 1
                        );
                    }
                }
            }
            Err(HttpError::RateLimited {
                status,
                retry_after,
            }) => {
                warn!("Rate limited on {}: status {}", url, status);
                self.rate_limiter.record_error(domain, true, retry_after);

                // Re-queue for retry if under retry limit
                if self.should_retry(id) {
                    self.frontier.mark_pending_for_retry(id)?;
                } else {
                    self.frontier.mark_failed(
                        id,
                        &format!("Rate limited: {}", status),
                        Some(status),
                    )?;
                }
            }
            Err(HttpError::ServerError(status)) => {
                warn!("Server error on {}: {}", url, status);
                self.rate_limiter.record_error(domain, false, None);

                if self.should_retry(id) {
                    self.frontier.mark_pending_for_retry(id)?;
                } else {
                    self.frontier.mark_failed(
                        id,
                        &format!("Server error: {}", status),
                        Some(status),
                    )?;
                }
            }
            Err(HttpError::ClientError(status)) => {
                // Client errors (404, 403, etc.) - don't retry
                debug!("Client error on {}: {}", url, status);
                self.frontier.mark_failed(
                    id,
                    &format!("Client error: {}", status),
                    Some(status),
                )?;
            }
            Err(e) => {
                error!("Error fetching {}: {}", url, e);
                self.rate_limiter.record_error(domain, false, None);

                if self.should_retry(id) {
                    self.frontier.mark_pending_for_retry(id)?;
                } else {
                    self.frontier.mark_failed(id, &e.to_string(), None)?;
                }
            }
        }

        Ok(())
    }

    async fn check_robots_allowed(&self, url: &Url) -> Result<bool> {
        let domain = url.host_str().unwrap_or("");
        let path = url.path();

        // Check cache first
        if let Some(parsed) = self.robots_cache.get(domain) {
            return Ok(parsed.is_allowed(path, &self.config.user_agent));
        }

        // Fetch robots.txt
        let robots_content = self.http_client.fetch_robots(domain).await?;

        // Cache the result
        self.robots_cache.set(domain, robots_content.as_deref());

        // Check crawl-delay and update rate limiter
        if let Some(ref content) = robots_content {
            let parsed = super::robots::ParsedRobots::parse(content);
            if let Some(delay) = parsed.get_crawl_delay(&self.config.user_agent) {
                // Convert crawl-delay (seconds between requests) to rate (requests per second)
                let rate = 1.0 / delay;
                self.rate_limiter.set_domain_delay(domain, rate);
                info!("Set crawl delay for {}: {} seconds", domain, delay);
            }
        }

        // Re-check with cached value
        if let Some(parsed) = self.robots_cache.get(domain) {
            return Ok(parsed.is_allowed(path, &self.config.user_agent));
        }

        // No robots.txt = allow
        Ok(true)
    }

    fn should_retry(&self, _id: i64) -> bool {
        // Could check retry_count from URL state, but for simplicity
        // we'll rely on the frontier's retry_count being incremented
        // and checked elsewhere
        true // Always allow retry (frontier tracks retry_count)
    }
}

#[derive(Debug, Clone)]
pub struct CrawlStats {
    pub pages_crawled: usize,
    pub pages_pending: usize,
    pub pages_failed: usize,
    pub storage_size: u64,
}

impl CrawlStats {
    pub fn human_readable_size(&self) -> String {
        let size = self.storage_size;
        if size < 1024 {
            format!("{} B", size)
        } else if size < 1024 * 1024 {
            format!("{:.1} KB", size as f64 / 1024.0)
        } else if size < 1024 * 1024 * 1024 {
            format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
        } else {
            format!("{:.1} GB", size as f64 / (1024.0 * 1024.0 * 1024.0))
        }
    }
}
