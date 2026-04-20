use anyhow::Result;
use rusqlite::{params, Connection};
use uuid::Uuid;

pub struct FtsIndex {
    conn: Connection,
    bm25_weights: [f64; 4], // url, title, description, content
}

#[derive(Debug, Clone)]
pub struct FtsDocument {
    pub page_id: Uuid,
    pub url: String,
    pub title: String,
    pub description: String,
    pub content: String,
    pub quality_score: f32,
    pub heading_count: usize,
    pub content_simhash: u64,
}

#[derive(Debug, Clone)]
pub struct FtsSearchResult {
    pub page_id: Uuid,
    pub url: String,
    pub title: String,
    pub description: String,
    pub snippet: String,
    pub rank: f64,
    pub quality_score: f32,
    pub content_simhash: u64,
}

impl FtsIndex {
    pub fn new(conn: Connection) -> Result<Self> {
        Self::with_bm25_weights(conn, [1.0, 5.0, 2.0, 1.0])
    }

    pub fn with_bm25_weights(conn: Connection, bm25_weights: [f64; 4]) -> Result<Self> {
        let index = Self {
            conn,
            bm25_weights,
        };
        index.init_schema()?;
        Ok(index)
    }

    /// Open an existing FTS index read-only (no schema migrations).
    /// Used for searching remote/imported indexes.
    pub fn open_readonly(conn: Connection) -> Result<Self> {
        Ok(Self {
            conn,
            bm25_weights: [1.0, 5.0, 2.0, 1.0],
        })
    }

    /// Get a reference to the underlying database connection.
    /// Used by VecStore to share the same database file.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn init_schema(&self) -> Result<()> {
        // Create schema_version table
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);",
        )?;

        let version: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_version",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if version < 1 {
            self.init_schema_v1()?;
            self.conn
                .execute("INSERT INTO schema_version (version) VALUES (1)", [])?;
        }

        if version < 2 {
            self.migrate_v1_to_v2()?;
            if version >= 1 {
                self.conn
                    .execute("UPDATE schema_version SET version = 2", [])?;
            } else {
                self.conn
                    .execute("INSERT INTO schema_version (version) VALUES (2)", [])?;
            }
        }

        if version < 3 {
            self.migrate_v2_to_v3()?;
            if version >= 1 {
                self.conn
                    .execute("UPDATE schema_version SET version = 3", [])?;
            } else {
                self.conn
                    .execute("INSERT INTO schema_version (version) VALUES (3)", [])?;
            }
        }

        if version < 4 {
            self.migrate_v3_to_v4()?;
            self.conn
                .execute("UPDATE schema_version SET version = 4", [])?;
        }

        Ok(())
    }

    fn init_schema_v1(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            -- Main pages table for metadata
            CREATE TABLE IF NOT EXISTS pages (
                page_id TEXT PRIMARY KEY,
                url TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                indexed_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE INDEX IF NOT EXISTS idx_pages_url ON pages(url);
            CREATE INDEX IF NOT EXISTS idx_pages_content_hash ON pages(content_hash);
            "#,
        )?;
        Ok(())
    }

    fn migrate_v2_to_v3(&self) -> Result<()> {
        let _ = self.conn.execute(
            "ALTER TABLE pages ADD COLUMN content_simhash INTEGER NOT NULL DEFAULT 0",
            [],
        );
        Ok(())
    }

    fn migrate_v3_to_v4(&self) -> Result<()> {
        // Add graph_authority column to pages (ignore error if already exists)
        let _ = self.conn.execute(
            "ALTER TABLE pages ADD COLUMN graph_authority REAL NOT NULL DEFAULT 0.0",
            [],
        );

        self.conn.execute_batch(
            r#"
            -- Link graph: outgoing links from crawled pages
            CREATE TABLE IF NOT EXISTS link_edges (
                source_page_id TEXT NOT NULL,
                target_url TEXT NOT NULL,
                anchor_text TEXT,
                UNIQUE(source_page_id, target_url)
            );

            CREATE INDEX IF NOT EXISTS idx_link_edges_target_url ON link_edges(target_url);
            CREATE INDEX IF NOT EXISTS idx_link_edges_source_page_id ON link_edges(source_page_id);

            -- Named entities extracted from pages
            CREATE TABLE IF NOT EXISTS entities (
                entity_id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                entity_type TEXT NOT NULL,
                canonical_name TEXT NOT NULL,
                UNIQUE(canonical_name, entity_type)
            );

            -- Junction: which entities appear on which pages
            CREATE TABLE IF NOT EXISTS page_entities (
                page_id TEXT NOT NULL,
                entity_id INTEGER NOT NULL REFERENCES entities(entity_id),
                mention_count INTEGER DEFAULT 1,
                source TEXT NOT NULL,
                confidence REAL DEFAULT 1.0,
                PRIMARY KEY (page_id, entity_id)
            );

            CREATE INDEX IF NOT EXISTS idx_page_entities_entity_id ON page_entities(entity_id);

            -- Chunk similarity graph for memory reinforcement
            CREATE TABLE IF NOT EXISTS similarity_edges (
                chunk_a INTEGER NOT NULL,
                chunk_b INTEGER NOT NULL,
                base_score REAL NOT NULL,
                interaction_boost REAL DEFAULT 0.0,
                combined_score REAL GENERATED ALWAYS AS (base_score + interaction_boost) STORED,
                created_at TEXT DEFAULT (datetime('now')),
                last_reinforced TEXT,
                PRIMARY KEY (chunk_a, chunk_b),
                CHECK (chunk_a < chunk_b)
            );

            CREATE INDEX IF NOT EXISTS idx_similarity_edges_chunk_a ON similarity_edges(chunk_a);
            CREATE INDEX IF NOT EXISTS idx_similarity_edges_chunk_b ON similarity_edges(chunk_b);
            CREATE INDEX IF NOT EXISTS idx_similarity_edges_combined_score ON similarity_edges(combined_score DESC);
            "#,
        )?;

        Ok(())
    }

    fn migrate_v1_to_v2(&self) -> Result<()> {
        // Add new columns (ignore errors if they already exist)
        let _ = self
            .conn
            .execute("ALTER TABLE pages ADD COLUMN description TEXT NOT NULL DEFAULT ''", []);
        let _ = self
            .conn
            .execute("ALTER TABLE pages ADD COLUMN quality_score REAL NOT NULL DEFAULT 0.5", []);
        let _ = self
            .conn
            .execute("ALTER TABLE pages ADD COLUMN heading_count INTEGER NOT NULL DEFAULT 0", []);

        // Drop old FTS table and triggers, recreate with description column
        self.conn.execute_batch(
            r#"
            DROP TRIGGER IF EXISTS pages_ai;
            DROP TRIGGER IF EXISTS pages_ad;
            DROP TRIGGER IF EXISTS pages_au;
            DROP TABLE IF EXISTS pages_fts;

            CREATE VIRTUAL TABLE IF NOT EXISTS pages_fts USING fts5(
                url,
                title,
                description,
                content,
                content='pages',
                content_rowid='rowid',
                tokenize='porter unicode61'
            );

            CREATE TRIGGER IF NOT EXISTS pages_ai AFTER INSERT ON pages BEGIN
                INSERT INTO pages_fts(rowid, url, title, description, content)
                VALUES (NEW.rowid, NEW.url, NEW.title, NEW.description, NEW.content);
            END;

            CREATE TRIGGER IF NOT EXISTS pages_ad AFTER DELETE ON pages BEGIN
                INSERT INTO pages_fts(pages_fts, rowid, url, title, description, content)
                VALUES ('delete', OLD.rowid, OLD.url, OLD.title, OLD.description, OLD.content);
            END;

            CREATE TRIGGER IF NOT EXISTS pages_au AFTER UPDATE ON pages BEGIN
                INSERT INTO pages_fts(pages_fts, rowid, url, title, description, content)
                VALUES ('delete', OLD.rowid, OLD.url, OLD.title, OLD.description, OLD.content);
                INSERT INTO pages_fts(rowid, url, title, description, content)
                VALUES (NEW.rowid, NEW.url, NEW.title, NEW.description, NEW.content);
            END;
            "#,
        )?;

        // Rebuild FTS index from existing pages data
        self.conn.execute_batch(
            r#"
            INSERT INTO pages_fts(pages_fts) VALUES('rebuild');
            "#,
        )?;

        Ok(())
    }

    pub fn index_document(&self, doc: &FtsDocument, content_hash: &str) -> Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO pages (page_id, url, title, description, content, quality_score, heading_count, content_simhash, content_hash)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(url) DO UPDATE SET
                page_id = excluded.page_id,
                title = excluded.title,
                description = excluded.description,
                content = excluded.content,
                quality_score = excluded.quality_score,
                heading_count = excluded.heading_count,
                content_simhash = excluded.content_simhash,
                content_hash = excluded.content_hash,
                updated_at = datetime('now')
            "#,
            params![
                doc.page_id.to_string(),
                doc.url,
                doc.title,
                doc.description,
                doc.content,
                doc.quality_score as f64,
                doc.heading_count as i64,
                doc.content_simhash as i64,
                content_hash,
            ],
        )?;

        Ok(())
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<FtsSearchResult>> {
        self.search_with_fallback(query, limit, 0)
    }

    /// Search with OR-fallback: if the AND query returns fewer than `or_threshold`
    /// results and the query has multiple terms, re-query with OR and append new hits.
    /// Pass `or_threshold = 0` to disable the fallback.
    ///
    /// OR-only results are capped to fill up to `or_threshold` total results,
    /// keeping the keyword pool small so they don't overwhelm vector results in RRF.
    pub fn search_with_fallback(
        &self,
        query: &str,
        limit: usize,
        or_threshold: usize,
    ) -> Result<Vec<FtsSearchResult>> {
        let fts_query = prepare_fts_query(query);
        let mut results = self.search_fts(&fts_query, limit)?;

        // If AND returned fewer than the threshold and we have multiple terms,
        // try OR to surface partial-match documents.
        if or_threshold > 0 && results.len() < or_threshold {
            let or_query = prepare_fts_query_or(query);
            if or_query != fts_query {
                let or_results = self.search_fts(&or_query, limit)?;
                let seen: std::collections::HashSet<String> =
                    results.iter().map(|r| r.url.clone()).collect();
                let budget = or_threshold.saturating_sub(results.len());
                let mut added = 0;
                for r in or_results {
                    if added >= budget {
                        break;
                    }
                    if !seen.contains(&r.url) {
                        results.push(r);
                        added += 1;
                    }
                }
            }
        }

        Ok(results)
    }

    fn search_fts(&self, fts_query: &str, limit: usize) -> Result<Vec<FtsSearchResult>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT
                p.page_id,
                p.url,
                p.title,
                p.description,
                snippet(pages_fts, 3, '<mark>', '</mark>', '...', 32) as snippet,
                bm25(pages_fts, ?2, ?3, ?4, ?5) as rank,
                p.quality_score,
                p.content_simhash
            FROM pages_fts
            JOIN pages p ON pages_fts.rowid = p.rowid
            WHERE pages_fts MATCH ?1
            ORDER BY rank
            LIMIT ?6
            "#,
        )?;

        let w = self.bm25_weights;
        let results = stmt.query_map(
            params![fts_query, w[0], w[1], w[2], w[3], limit as i64],
            |row| {
            Ok(FtsSearchResult {
                page_id: row.get::<_, String>(0)?.parse().unwrap_or(Uuid::nil()),
                url: row.get(1)?,
                title: row.get(2)?,
                description: row.get::<_, String>(3).unwrap_or_default(),
                snippet: row.get(4)?,
                rank: row.get(5)?,
                quality_score: row.get::<_, f64>(6).unwrap_or(0.5) as f32,
                content_simhash: row.get::<_, i64>(7).unwrap_or(0) as u64,
            })
        })?;

        results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn get_document(&self, url: &str) -> Result<Option<FtsDocument>> {
        let mut stmt = self.conn.prepare(
            "SELECT page_id, url, title, description, content, quality_score, heading_count, content_simhash FROM pages WHERE url = ?1",
        )?;

        let result = stmt.query_row(params![url], |row| {
            Ok(FtsDocument {
                page_id: row.get::<_, String>(0)?.parse().unwrap_or(Uuid::nil()),
                url: row.get(1)?,
                title: row.get(2)?,
                description: row.get(3)?,
                content: row.get(4)?,
                quality_score: row.get::<_, f64>(5).unwrap_or(0.5) as f32,
                heading_count: row.get::<_, i64>(6).unwrap_or(0) as usize,
                content_simhash: row.get::<_, i64>(7).unwrap_or(0) as u64,
            })
        });

        match result {
            Ok(doc) => Ok(Some(doc)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Get all (url, content_simhash) pairs for deduplication.
    pub fn get_all_simhashes(&self) -> Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT url, content_simhash FROM pages"
        )?;
        let results = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
        })?;
        results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Delete all documents matching a domain (URL substring match).
    pub fn delete_by_domain(&self, domain: &str) -> Result<usize> {
        let pattern = format!("%{}%", domain);
        let count = self
            .conn
            .execute("DELETE FROM pages WHERE url LIKE ?1", params![pattern])?;
        Ok(count)
    }

    /// Delete all documents.
    pub fn delete_all(&self) -> Result<usize> {
        let count = self.conn.execute("DELETE FROM pages", [])?;
        Ok(count)
    }

    pub fn delete_document(&self, url: &str) -> Result<bool> {
        let rows_affected = self
            .conn
            .execute("DELETE FROM pages WHERE url = ?1", params![url])?;

        Ok(rows_affected > 0)
    }

    pub fn is_indexed(&self, content_hash: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pages WHERE content_hash = ?1",
            params![content_hash],
            |row| row.get(0),
        )?;

        Ok(count > 0)
    }

    pub fn get_stats(&self) -> Result<FtsStats> {
        let document_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM pages", [], |row| row.get(0))?;

        let total_content_length: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM pages",
            [],
            |row| row.get(0),
        )?;

        Ok(FtsStats {
            document_count: document_count as usize,
            total_content_length: total_content_length as usize,
        })
    }

    pub fn rebuild_fts(&self) -> Result<()> {
        self.conn
            .execute("INSERT INTO pages_fts(pages_fts) VALUES('rebuild')", [])?;
        Ok(())
    }

}

/// Prepare a search query for FTS5.
///
/// Rules:
/// - Quoted phrases are preserved as-is for exact match: "web framework" → "web framework"
/// - Unquoted terms are individually quoted and AND-joined (FTS5 implicit AND):
///   python web → "python" "web"
/// - Special characters are stripped from individual terms (not phrases)
/// - Terms are split on `.`, `-`, `_` for sub-terms (e.g. "node.js" → "node" "js")
/// - Empty terms after cleaning are skipped
fn prepare_fts_query(query: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut chars = query.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch == '"' {
            // Extract quoted phrase
            chars.next(); // consume opening quote
            let phrase: String = chars.by_ref().take_while(|&c| c != '"').collect();
            let trimmed = phrase.trim();
            if !trimmed.is_empty() {
                parts.push(format!("\"{}\"", trimmed));
            }
        } else if ch.is_whitespace() {
            chars.next(); // skip whitespace
        } else {
            // Extract unquoted term
            let term: String = chars
                .by_ref()
                .take_while(|c| !c.is_whitespace() && *c != '"')
                .collect();
            let clean: String = term
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
                .collect();
            // Split on delimiters for sub-terms
            for part in clean.split(['.', '-', '_']) {
                let part = part.trim();
                if !part.is_empty() {
                    parts.push(format!("\"{}\"", part));
                }
            }
        }
    }

    parts.join(" ")
}

/// Like `prepare_fts_query` but joins terms with OR instead of implicit AND.
/// Quoted phrases are still preserved as-is. Returns the same string as
/// `prepare_fts_query` when there is only one term (OR is meaningless).
fn prepare_fts_query_or(query: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut chars = query.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch == '"' {
            chars.next();
            let phrase: String = chars.by_ref().take_while(|&c| c != '"').collect();
            let trimmed = phrase.trim();
            if !trimmed.is_empty() {
                parts.push(format!("\"{}\"", trimmed));
            }
        } else if ch.is_whitespace() {
            chars.next();
        } else {
            let term: String = chars
                .by_ref()
                .take_while(|c| !c.is_whitespace() && *c != '"')
                .collect();
            let clean: String = term
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
                .collect();
            for part in clean.split(['.', '-', '_']) {
                let part = part.trim();
                if !part.is_empty() {
                    parts.push(format!("\"{}\"", part));
                }
            }
        }
    }

    parts.join(" OR ")
}

#[derive(Debug, Clone)]
pub struct FtsStats {
    pub document_count: usize,
    pub total_content_length: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_index() -> FtsIndex {
        let conn = Connection::open_in_memory().unwrap();
        FtsIndex::new(conn).unwrap()
    }

    #[test]
    fn test_index_and_search() {
        let index = create_test_index();

        let doc = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/test".to_string(),
            title: "Test Page".to_string(),
            description: String::new(),
            content: "This is some test content about Rust programming.".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc, "hash123").unwrap();

        let results = index.search("rust programming", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/test");
    }

    #[test]
    fn test_search_no_results() {
        let index = create_test_index();

        let doc = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/test".to_string(),
            title: "Test Page".to_string(),
            content: "Content about Python.".to_string(),
            description: String::new(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc, "hash123").unwrap();

        let results = index.search("javascript", 10).unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_update_document() {
        let index = create_test_index();

        let page_id = Uuid::new_v4();

        let doc1 = FtsDocument {
            page_id,
            url: "https://example.com/test".to_string(),
            title: "Original Title".to_string(),
            description: String::new(),
            content: "Original content".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc1, "hash1").unwrap();

        let doc2 = FtsDocument {
            page_id,
            url: "https://example.com/test".to_string(),
            title: "Updated Title".to_string(),
            description: String::new(),
            content: "Updated content about Rust".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc2, "hash2").unwrap();

        // Should find with new content
        let results = index.search("rust", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "Updated Title");

        // Should not find with old content
        let results = index.search("original", 10).unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_delete_document() {
        let index = create_test_index();

        let doc = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/test".to_string(),
            title: "Test".to_string(),
            description: String::new(),
            content: "Test content".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc, "hash").unwrap();
        assert!(index
            .get_document("https://example.com/test")
            .unwrap()
            .is_some());

        let deleted = index.delete_document("https://example.com/test").unwrap();
        assert!(deleted);

        assert!(index
            .get_document("https://example.com/test")
            .unwrap()
            .is_none());
    }

    #[test]
    fn test_is_indexed() {
        let index = create_test_index();

        assert!(!index.is_indexed("hash123").unwrap());

        let doc = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/test".to_string(),
            title: "Test".to_string(),
            content: "Content".to_string(),
            description: String::new(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc, "hash123").unwrap();
        assert!(index.is_indexed("hash123").unwrap());
    }

    #[test]
    fn test_stats() {
        let index = create_test_index();

        let stats = index.get_stats().unwrap();
        assert_eq!(stats.document_count, 0);

        let doc = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/test".to_string(),
            title: "Test".to_string(),
            description: String::new(),
            content: "Some content".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc, "hash").unwrap();

        let stats = index.get_stats().unwrap();
        assert_eq!(stats.document_count, 1);
        assert!(stats.total_content_length > 0);
    }

    #[test]
    fn test_delete_by_domain() {
        let index = create_test_index();

        let docs = vec![
            ("https://example.com/a", "Page A", "Content A"),
            ("https://example.com/b", "Page B", "Content B"),
            ("https://other.com/c", "Page C", "Content C"),
        ];
        for (url, title, content) in &docs {
            let doc = FtsDocument {
                page_id: Uuid::new_v4(),
                url: url.to_string(),
                title: title.to_string(),
                description: String::new(),
                content: content.to_string(),
                quality_score: 0.5,
                heading_count: 0,
                content_simhash: 0,
            };
            index
                .index_document(&doc, &format!("hash_{}", url))
                .unwrap();
        }

        let deleted = index.delete_by_domain("example.com").unwrap();
        assert_eq!(deleted, 2);

        let stats = index.get_stats().unwrap();
        assert_eq!(stats.document_count, 1);
    }

    #[test]
    fn test_delete_all() {
        let index = create_test_index();

        for i in 0..3 {
            let doc = FtsDocument {
                page_id: Uuid::new_v4(),
                url: format!("https://example.com/{}", i),
                title: format!("Page {}", i),
                description: String::new(),
                content: format!("Content {}", i),
                quality_score: 0.5,
                heading_count: 0,
                content_simhash: 0,
            };
            index.index_document(&doc, &format!("hash_{}", i)).unwrap();
        }

        let deleted = index.delete_all().unwrap();
        assert_eq!(deleted, 3);

        let stats = index.get_stats().unwrap();
        assert_eq!(stats.document_count, 0);
    }

    #[test]
    fn test_prepare_fts_query_and_default() {
        let result = prepare_fts_query("python web framework");
        assert_eq!(result, "\"python\" \"web\" \"framework\"");
    }

    #[test]
    fn test_prepare_fts_query_phrase() {
        let result = prepare_fts_query("\"web framework\"");
        assert_eq!(result, "\"web framework\"");
    }

    #[test]
    fn test_prepare_fts_query_single_term() {
        let result = prepare_fts_query("rust");
        assert_eq!(result, "\"rust\"");
    }

    #[test]
    fn test_prepare_fts_query_empty() {
        let result = prepare_fts_query("");
        assert_eq!(result, "");
    }

    #[test]
    fn test_prepare_fts_query_special_chars() {
        let result = prepare_fts_query("C++ node.js");
        assert_eq!(result, "\"C\" \"node\" \"js\"");
    }

    #[test]
    fn test_prepare_fts_query_mixed_phrase_and_terms() {
        let result = prepare_fts_query("\"database proxy\" postgres");
        assert_eq!(result, "\"database proxy\" \"postgres\"");
    }

    #[test]
    fn test_prepare_fts_query_or() {
        let result = prepare_fts_query_or("AI artificial intelligence");
        assert_eq!(result, "\"AI\" OR \"artificial\" OR \"intelligence\"");
    }

    #[test]
    fn test_prepare_fts_query_or_single_term() {
        // Single term: OR version is the same as AND version
        let and_result = prepare_fts_query("rust");
        let or_result = prepare_fts_query_or("rust");
        assert_eq!(and_result, or_result);
    }

    #[test]
    fn test_search_with_or_fallback() {
        let index = create_test_index();

        // Doc 1: matches both "rust" and "programming"
        let doc1 = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/both".to_string(),
            title: "Rust Programming".to_string(),
            description: String::new(),
            content: "A guide to Rust programming language.".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        // Doc 2: matches only "rust"
        let doc2 = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/rust-only".to_string(),
            title: "Rust Tooling".to_string(),
            description: String::new(),
            content: "Cargo and other Rust tools.".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };

        index.index_document(&doc1, "hash1").unwrap();
        index.index_document(&doc2, "hash2").unwrap();

        // AND search: only doc1 matches both terms
        let and_results = index.search("rust programming", 10).unwrap();
        assert_eq!(and_results.len(), 1);
        assert_eq!(and_results[0].url, "https://example.com/both");

        // With OR fallback (threshold=5, we only have 1 AND result):
        let fallback_results = index
            .search_with_fallback("rust programming", 10, 5)
            .unwrap();
        assert_eq!(fallback_results.len(), 2);
        // AND result should come first
        assert_eq!(fallback_results[0].url, "https://example.com/both");
        assert_eq!(fallback_results[1].url, "https://example.com/rust-only");
    }

    #[test]
    fn test_migrate_to_v4_creates_graph_tables() {
        let index = create_test_index();
        let conn = &index.conn;

        // Verify schema_version is 4
        let version: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_version",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, 4, "schema_version should be 4");

        // Verify link_edges table exists with expected columns
        let link_edges_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('link_edges')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(link_edges_count > 0, "link_edges table should exist");

        // Verify entities table exists
        let entities_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('entities')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(entities_count > 0, "entities table should exist");

        // Verify page_entities table exists
        let page_entities_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('page_entities')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(page_entities_count > 0, "page_entities table should exist");

        // Verify similarity_edges table exists
        let similarity_edges_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('similarity_edges')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            similarity_edges_count > 0,
            "similarity_edges table should exist"
        );

        // Verify graph_authority column exists on pages
        let graph_authority_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name = 'graph_authority'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            graph_authority_exists, 1,
            "graph_authority column should exist on pages"
        );
    }

    #[test]
    fn test_simhash_stored_and_retrieved() {
        let index = create_test_index();
        let doc = FtsDocument {
            page_id: Uuid::new_v4(),
            url: "https://example.com/test".to_string(),
            title: "Test".to_string(),
            description: String::new(),
            content: "Test content".to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 12345u64,
        };
        index.index_document(&doc, "hash").unwrap();

        let hashes = index.get_all_simhashes().unwrap();
        assert_eq!(hashes.len(), 1);
        assert_eq!(hashes[0].1, 12345u64);
    }
}
