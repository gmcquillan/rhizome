use anyhow::Result;
use rusqlite::Connection;
use std::path::Path;

pub fn init_crawl_db(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let conn = Connection::open(path)?;

    conn.execute_batch(
        r#"
        -- URL frontier table
        CREATE TABLE IF NOT EXISTS urls (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url TEXT NOT NULL UNIQUE,
            url_hash TEXT NOT NULL,
            domain TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            depth INTEGER NOT NULL DEFAULT 0,
            priority INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now')),
            last_crawled_at TEXT,
            content_hash TEXT,
            http_status INTEGER,
            error_message TEXT,
            retry_count INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_urls_status ON urls(status);
        CREATE INDEX IF NOT EXISTS idx_urls_domain ON urls(domain);
        CREATE INDEX IF NOT EXISTS idx_urls_priority ON urls(priority DESC, id ASC);
        CREATE INDEX IF NOT EXISTS idx_urls_url_hash ON urls(url_hash);

        -- robots.txt cache
        CREATE TABLE IF NOT EXISTS robots_cache (
            domain TEXT PRIMARY KEY,
            content TEXT,
            crawl_delay REAL,
            fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
            expires_at TEXT NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_robots_expires ON robots_cache(expires_at);

        -- Domain rate limit state
        CREATE TABLE IF NOT EXISTS domain_state (
            domain TEXT PRIMARY KEY,
            last_request_at TEXT,
            backoff_until TEXT,
            consecutive_errors INTEGER NOT NULL DEFAULT 0
        );
        "#,
    )?;

    Ok(conn)
}

pub fn init_seeds_db(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let conn = Connection::open(path)?;

    conn.execute_batch("PRAGMA foreign_keys = ON;")?;

    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS profiles (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            depth INTEGER NOT NULL DEFAULT 3,
            scope TEXT NOT NULL DEFAULT 'same-domain',
            rate_limit REAL NOT NULL DEFAULT 1.5,
            concurrency INTEGER NOT NULL DEFAULT 4,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        );

        CREATE TABLE IF NOT EXISTS seeds (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
            url TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            UNIQUE(profile_id, url)
        );
        "#,
    )?;

    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_init_seeds_db() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("seeds.db");
        let conn = init_seeds_db(&db_path).unwrap();

        // Verify tables exist
        let count: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('profiles', 'seeds')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);

        // Verify foreign keys are enabled
        let fk: i32 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fk, 1);
    }

    #[test]
    fn test_init_crawl_db() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let conn = init_crawl_db(&db_path).unwrap();

        // Verify tables exist
        let count: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='urls'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }
}
