use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

impl UrlStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for UrlStatus {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match s {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => Self::Pending,
        })
    }
}

#[derive(Debug, Clone)]
pub struct UrlState {
    pub id: i64,
    pub url: String,
    pub url_hash: String,
    pub domain: String,
    pub status: UrlStatus,
    pub depth: u32,
    pub priority: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_crawled_at: Option<DateTime<Utc>>,
    pub content_hash: Option<String>,
    pub http_status: Option<u16>,
    pub error_message: Option<String>,
    pub retry_count: u32,
}

pub struct Frontier {
    conn: Arc<Mutex<Connection>>,
}

impl Frontier {
    pub fn new(conn: Connection) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
        }
    }

    pub fn add_url(&self, url: &str, depth: u32) -> Result<bool> {
        let parsed = Url::parse(url)?;
        let normalized = normalize_url(&parsed);
        let url_hash = hash_url(&normalized);
        let domain = parsed.host_str().unwrap_or("").to_string();

        // Priority: prefer shorter URLs and lower depth (breadth-first)
        let priority = -(depth as i32 * 1000 + normalized.len() as i32);

        let conn = self.conn.lock().unwrap();
        let result = conn.execute(
            "INSERT OR IGNORE INTO urls (url, url_hash, domain, depth, priority) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![normalized, url_hash, domain, depth, priority],
        )?;

        Ok(result > 0)
    }

    pub fn add_urls(&self, urls: &[String], depth: u32) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let mut count = 0;

        for url in urls {
            if let Ok(parsed) = Url::parse(url) {
                let normalized = normalize_url(&parsed);
                let url_hash = hash_url(&normalized);
                let domain = parsed.host_str().unwrap_or("").to_string();
                let priority = -(depth as i32 * 1000 + normalized.len() as i32);

                if conn.execute(
                    "INSERT OR IGNORE INTO urls (url, url_hash, domain, depth, priority) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![normalized, url_hash, domain, depth, priority],
                ).is_ok() {
                    count += 1;
                }
            }
        }

        Ok(count)
    }

    pub fn get_next_url(&self) -> Result<Option<UrlState>> {
        let conn = self.conn.lock().unwrap();

        // Get highest priority pending URL
        let mut stmt = conn.prepare(
            "SELECT id, url, url_hash, domain, status, depth, priority,
                    created_at, updated_at, last_crawled_at, content_hash,
                    http_status, error_message, retry_count
             FROM urls
             WHERE status = 'pending'
             ORDER BY priority DESC, id ASC
             LIMIT 1",
        )?;

        let result = stmt.query_row([], |row| {
            Ok(UrlState {
                id: row.get(0)?,
                url: row.get(1)?,
                url_hash: row.get(2)?,
                domain: row.get(3)?,
                status: row.get::<_, String>(4)?.parse().unwrap(),
                depth: row.get(5)?,
                priority: row.get(6)?,
                created_at: parse_datetime(&row.get::<_, String>(7)?),
                updated_at: parse_datetime(&row.get::<_, String>(8)?),
                last_crawled_at: row.get::<_, Option<String>>(9)?.map(|s| parse_datetime(&s)),
                content_hash: row.get(10)?,
                http_status: row.get::<_, Option<i32>>(11)?.map(|v| v as u16),
                error_message: row.get(12)?,
                retry_count: row.get(13)?,
            })
        });

        match result {
            Ok(state) => Ok(Some(state)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn get_next_url_excluding(&self, skip_domains: &HashSet<String>) -> Result<Option<UrlState>> {
        if skip_domains.is_empty() {
            return self.get_next_url();
        }

        let conn = self.conn.lock().unwrap();

        // Build placeholders for the NOT IN clause
        let placeholders: Vec<String> = (1..=skip_domains.len()).map(|i| format!("?{}", i)).collect();
        let sql = format!(
            "SELECT id, url, url_hash, domain, status, depth, priority,
                    created_at, updated_at, last_crawled_at, content_hash,
                    http_status, error_message, retry_count
             FROM urls
             WHERE status = 'pending' AND domain NOT IN ({})
             ORDER BY priority DESC, id ASC
             LIMIT 1",
            placeholders.join(", ")
        );

        let mut stmt = conn.prepare(&sql)?;
        let domains: Vec<&str> = skip_domains.iter().map(|s| s.as_str()).collect();
        let params: Vec<&dyn rusqlite::ToSql> = domains.iter().map(|d| d as &dyn rusqlite::ToSql).collect();

        let result = stmt.query_row(params.as_slice(), |row| {
            Ok(UrlState {
                id: row.get(0)?,
                url: row.get(1)?,
                url_hash: row.get(2)?,
                domain: row.get(3)?,
                status: row.get::<_, String>(4)?.parse().unwrap(),
                depth: row.get(5)?,
                priority: row.get(6)?,
                created_at: parse_datetime(&row.get::<_, String>(7)?),
                updated_at: parse_datetime(&row.get::<_, String>(8)?),
                last_crawled_at: row.get::<_, Option<String>>(9)?.map(|s| parse_datetime(&s)),
                content_hash: row.get(10)?,
                http_status: row.get::<_, Option<i32>>(11)?.map(|v| v as u16),
                error_message: row.get(12)?,
                retry_count: row.get(13)?,
            })
        });

        match result {
            Ok(state) => Ok(Some(state)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn mark_in_progress(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE urls SET status = 'in_progress', updated_at = datetime('now') WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    pub fn mark_completed(&self, id: i64, content_hash: &str, http_status: u16) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE urls SET status = 'completed', updated_at = datetime('now'),
             last_crawled_at = datetime('now'), content_hash = ?1, http_status = ?2,
             error_message = NULL
             WHERE id = ?3",
            params![content_hash, http_status as i32, id],
        )?;
        Ok(())
    }

    pub fn mark_failed(&self, id: i64, error: &str, http_status: Option<u16>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE urls SET status = 'failed', updated_at = datetime('now'),
             error_message = ?1, http_status = ?2, retry_count = retry_count + 1
             WHERE id = ?3",
            params![error, http_status.map(|s| s as i32), id],
        )?;
        Ok(())
    }

    pub fn mark_pending_for_retry(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE urls SET status = 'pending', updated_at = datetime('now') WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    pub fn url_exists(&self, url: &str) -> Result<bool> {
        if let Ok(parsed) = Url::parse(url) {
            let normalized = normalize_url(&parsed);
            let url_hash = hash_url(&normalized);

            let conn = self.conn.lock().unwrap();
            let count: i32 = conn.query_row(
                "SELECT COUNT(*) FROM urls WHERE url_hash = ?1",
                [&url_hash],
                |row| row.get(0),
            )?;

            Ok(count > 0)
        } else {
            Ok(false)
        }
    }

    pub fn get_stats(&self) -> Result<FrontierStats> {
        let conn = self.conn.lock().unwrap();

        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM urls WHERE status = 'pending'",
            [],
            |row| row.get(0),
        )?;

        let in_progress: i64 = conn.query_row(
            "SELECT COUNT(*) FROM urls WHERE status = 'in_progress'",
            [],
            |row| row.get(0),
        )?;

        let completed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM urls WHERE status = 'completed'",
            [],
            |row| row.get(0),
        )?;

        let failed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM urls WHERE status = 'failed'",
            [],
            |row| row.get(0),
        )?;

        Ok(FrontierStats {
            pending: pending as usize,
            in_progress: in_progress as usize,
            completed: completed as usize,
            failed: failed as usize,
        })
    }

    /// Delete all URLs matching a domain pattern.
    pub fn delete_by_domain(&self, domain: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let pattern = format!("%{}%", domain);
        let count = conn.execute("DELETE FROM urls WHERE url LIKE ?1", params![pattern])?;
        Ok(count)
    }

    /// Clear all URLs from the frontier.
    pub fn clear(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute("DELETE FROM urls", [])?;
        Ok(count)
    }

    pub fn reset_in_progress(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute(
            "UPDATE urls SET status = 'pending' WHERE status = 'in_progress'",
            [],
        )?;
        Ok(count)
    }
}

#[derive(Debug, Clone)]
pub struct FrontierStats {
    pub pending: usize,
    pub in_progress: usize,
    pub completed: usize,
    pub failed: usize,
}

impl FrontierStats {
    pub fn total(&self) -> usize {
        self.pending + self.in_progress + self.completed + self.failed
    }
}

pub fn normalize_url(url: &Url) -> String {
    let mut normalized = url.clone();

    // Normalize http → https
    if normalized.scheme() == "http" {
        normalized.set_scheme("https").ok();
    }

    // Strip www. prefix
    if let Some(host) = normalized.host_str().map(|h| h.to_string()) {
        if let Some(stripped) = host.strip_prefix("www.") {
            normalized.set_host(Some(stripped)).ok();
        }
    }

    // Remove default ports
    if let Some(port) = normalized.port() {
        if (normalized.scheme() == "http" && port == 80)
            || (normalized.scheme() == "https" && port == 443)
        {
            normalized.set_port(None).ok();
        }
    }

    // Remove fragment
    normalized.set_fragment(None);

    // Remove trailing slash for non-root paths
    let path = normalized.path().to_string();
    if path.len() > 1 && path.ends_with('/') {
        normalized.set_path(&path[..path.len() - 1]);
    }

    // Sort query parameters for consistency
    let mut pairs: Vec<(String, String)> = normalized
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    pairs.sort();

    if pairs.is_empty() {
        normalized.set_query(None);
    } else {
        let sorted_query: String = pairs
            .iter()
            .map(|(k, v)| {
                if v.is_empty() {
                    k.clone()
                } else {
                    format!("{}={}", k, v)
                }
            })
            .collect::<Vec<_>>()
            .join("&");
        normalized.set_query(Some(&sorted_query));
    }

    normalized.to_string()
}

fn hash_url(url: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(url.as_bytes());
    hex::encode(hasher.finalize())
}

fn parse_datetime(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| {
            // Try SQLite datetime format
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
                .map(|dt| DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc))
                .unwrap_or_else(|_| Utc::now())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_crawl_db;
    use tempfile::tempdir;

    #[test]
    fn test_normalize_url() {
        let url = Url::parse("https://example.com:443/path/?b=2&a=1#fragment").unwrap();
        let normalized = normalize_url(&url);
        assert_eq!(normalized, "https://example.com/path?a=1&b=2");

        // http → https
        let url = Url::parse("http://example.com/page").unwrap();
        assert_eq!(normalize_url(&url), "https://example.com/page");

        // www. stripping
        let url = Url::parse("https://www.example.com/page").unwrap();
        assert_eq!(normalize_url(&url), "https://example.com/page");

        // Both: http + www
        let url = Url::parse("http://www.techmeme.com/").unwrap();
        assert_eq!(normalize_url(&url), "https://techmeme.com/");
    }

    #[test]
    fn test_frontier_operations() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let conn = init_crawl_db(&db_path).unwrap();
        let frontier = Frontier::new(conn);

        // Add URL
        assert!(frontier.add_url("https://example.com/page", 0).unwrap());

        // Duplicate should return false
        assert!(!frontier.add_url("https://example.com/page", 0).unwrap());

        // Get next URL
        let url_state = frontier.get_next_url().unwrap().unwrap();
        assert_eq!(url_state.url, "https://example.com/page");
        assert_eq!(url_state.status, UrlStatus::Pending);

        // Mark in progress
        frontier.mark_in_progress(url_state.id).unwrap();

        // Get stats
        let stats = frontier.get_stats().unwrap();
        assert_eq!(stats.in_progress, 1);
        assert_eq!(stats.pending, 0);
    }

    #[test]
    fn test_delete_by_domain() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let conn = init_crawl_db(&db_path).unwrap();
        let frontier = Frontier::new(conn);

        frontier.add_url("https://example.com/a", 0).unwrap();
        frontier.add_url("https://example.com/b", 0).unwrap();
        frontier.add_url("https://other.com/c", 0).unwrap();

        let deleted = frontier.delete_by_domain("example.com").unwrap();
        assert_eq!(deleted, 2);

        let stats = frontier.get_stats().unwrap();
        assert_eq!(stats.total(), 1);
    }

    #[test]
    fn test_clear() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let conn = init_crawl_db(&db_path).unwrap();
        let frontier = Frontier::new(conn);

        frontier.add_url("https://example.com/a", 0).unwrap();
        frontier.add_url("https://other.com/b", 0).unwrap();

        let deleted = frontier.clear().unwrap();
        assert_eq!(deleted, 2);

        let stats = frontier.get_stats().unwrap();
        assert_eq!(stats.total(), 0);
    }

    #[test]
    fn test_url_exists() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let conn = init_crawl_db(&db_path).unwrap();
        let frontier = Frontier::new(conn);

        frontier.add_url("https://example.com/page", 0).unwrap();

        assert!(frontier.url_exists("https://example.com/page").unwrap());
        assert!(!frontier.url_exists("https://example.com/other").unwrap());
    }
}
