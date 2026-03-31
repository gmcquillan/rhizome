use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use std::path::Path;
use tracing::info;

use crate::indexer::engine::register_sqlite_vec;

/// Export a subset of the index to a standalone database file.
///
/// The exported DB contains pages, pages_fts, chunks, vec_chunks,
/// and a metadata table describing the source.
pub fn export_index(
    index_db_path: &Path,
    output_path: &Path,
    domains: &[String],
    node_name: &str,
    embedding_model: &str,
    embedding_dimension: usize,
) -> Result<ExportStats> {
    if domains.is_empty() {
        return Err(anyhow!("No domains specified for export"));
    }

    if output_path.exists() {
        return Err(anyhow!(
            "Output file already exists: {}",
            output_path.display()
        ));
    }

    // Ensure sqlite-vec is registered
    register_sqlite_vec();

    // Open the source index database
    let conn = Connection::open(index_db_path)?;

    // Create the export database by attaching it
    let export_path_str = output_path
        .to_str()
        .ok_or_else(|| anyhow!("Invalid output path"))?;
    conn.execute("ATTACH DATABASE ?1 AS export", params![export_path_str])?;

    // Create schema in the export database
    create_export_schema(&conn)?;

    // Build domain filter (LIKE patterns)
    let domain_conditions: Vec<String> = domains
        .iter()
        .enumerate()
        .map(|(i, _)| format!("url LIKE ?{}", i + 1))
        .collect();
    let where_clause = domain_conditions.join(" OR ");
    let domain_patterns: Vec<String> = domains.iter().map(|d| format!("%{}%", d)).collect();

    // Copy pages matching the domain filter
    let pages_query = format!(
        "INSERT INTO export.pages SELECT * FROM main.pages WHERE {}",
        where_clause
    );
    let pages_count = execute_with_domain_params(&conn, &pages_query, &domain_patterns)?;
    info!("Exported {} pages", pages_count);

    // Rebuild FTS index in export DB from the copied pages
    conn.execute_batch(
        "INSERT INTO export.pages_fts(export.pages_fts) VALUES('rebuild')",
    )?;

    // Copy chunks matching the domain filter
    let chunks_query = format!(
        "INSERT INTO export.chunks SELECT * FROM main.chunks WHERE {}",
        where_clause
    );
    let chunks_count = execute_with_domain_params(&conn, &chunks_query, &domain_patterns)?;
    info!("Exported {} chunks", chunks_count);

    // Copy vector embeddings for the exported chunks.
    // vec0 tables don't support INSERT...SELECT cross-database,
    // so we copy row by row.
    let vec_count = copy_vectors(&conn, &domain_patterns)?;
    info!("Exported {} vectors", vec_count);

    // Write metadata
    write_metadata(&conn, node_name, embedding_model, embedding_dimension)?;

    conn.execute("DETACH DATABASE export", [])?;

    Ok(ExportStats {
        pages: pages_count,
        chunks: chunks_count,
        vectors: vec_count,
    })
}

/// Copy vectors one-by-one since vec0 doesn't support INSERT...SELECT across attached DBs.
fn copy_vectors(conn: &Connection, domain_patterns: &[String]) -> Result<usize> {
    // Get rowids of chunks that were exported
    let domain_conditions: Vec<String> = domain_patterns
        .iter()
        .enumerate()
        .map(|(i, _)| format!("url LIKE ?{}", i + 1))
        .collect();
    let where_clause = domain_conditions.join(" OR ");

    let query = format!(
        "SELECT c.rowid FROM main.chunks c WHERE {}",
        where_clause
    );

    let mut stmt = conn.prepare(&query)?;
    let rowids: Vec<i64> = stmt
        .query_map(
            rusqlite::params_from_iter(domain_patterns.iter()),
            |row| row.get(0),
        )?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    let mut count = 0;
    for rowid in &rowids {
        // Read embedding from source
        let embedding: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM main.vec_chunks WHERE rowid = ?1",
                params![rowid],
                |row| row.get(0),
            )
            .ok();

        if let Some(emb) = embedding {
            // Need to map to export DB rowid — since we copied chunks with same schema,
            // the export.chunks table has matching chunk_ids but different rowids.
            // Look up the chunk_id for this rowid in main, then find the rowid in export.
            let chunk_id: String = conn.query_row(
                "SELECT chunk_id FROM main.chunks WHERE rowid = ?1",
                params![rowid],
                |row| row.get(0),
            )?;

            let export_rowid: i64 = conn.query_row(
                "SELECT rowid FROM export.chunks WHERE chunk_id = ?1",
                params![chunk_id],
                |row| row.get(0),
            )?;

            conn.execute(
                "INSERT INTO export.vec_chunks(rowid, embedding) VALUES (?1, ?2)",
                params![export_rowid, emb],
            )?;
            count += 1;
        }
    }

    Ok(count)
}

fn create_export_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS export.pages (
            page_id TEXT PRIMARY KEY,
            url TEXT NOT NULL UNIQUE,
            title TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            content TEXT NOT NULL,
            quality_score REAL NOT NULL DEFAULT 0.5,
            heading_count INTEGER NOT NULL DEFAULT 0,
            content_simhash INTEGER NOT NULL DEFAULT 0,
            content_hash TEXT NOT NULL,
            indexed_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        );

        CREATE INDEX IF NOT EXISTS export.idx_pages_url ON pages(url);
        CREATE INDEX IF NOT EXISTS export.idx_pages_content_hash ON pages(content_hash);

        CREATE VIRTUAL TABLE IF NOT EXISTS export.pages_fts USING fts5(
            url,
            title,
            description,
            content,
            content='pages',
            content_rowid='rowid',
            tokenize='porter unicode61'
        );

        CREATE TRIGGER IF NOT EXISTS export.pages_ai AFTER INSERT ON pages BEGIN
            INSERT INTO pages_fts(rowid, url, title, description, content)
            VALUES (NEW.rowid, NEW.url, NEW.title, NEW.description, NEW.content);
        END;

        CREATE TRIGGER IF NOT EXISTS export.pages_ad AFTER DELETE ON pages BEGIN
            INSERT INTO pages_fts(pages_fts, rowid, url, title, description, content)
            VALUES ('delete', OLD.rowid, OLD.url, OLD.title, OLD.description, OLD.content);
        END;

        CREATE TRIGGER IF NOT EXISTS export.pages_au AFTER UPDATE ON pages BEGIN
            INSERT INTO pages_fts(pages_fts, rowid, url, title, description, content)
            VALUES ('delete', OLD.rowid, OLD.url, OLD.title, OLD.description, OLD.content);
            INSERT INTO pages_fts(rowid, url, title, description, content)
            VALUES (NEW.rowid, NEW.url, NEW.title, NEW.description, NEW.content);
        END;

        CREATE TABLE IF NOT EXISTS export.chunks (
            rowid INTEGER PRIMARY KEY AUTOINCREMENT,
            chunk_id TEXT NOT NULL UNIQUE,
            page_id TEXT NOT NULL,
            url TEXT NOT NULL,
            title TEXT NOT NULL,
            chunk_text TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            quality_score REAL NOT NULL,
            content_simhash INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS export.idx_chunks_url ON chunks(url);

        CREATE TABLE IF NOT EXISTS export.metadata (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS export.schema_version (version INTEGER NOT NULL);
        INSERT INTO export.schema_version (version) VALUES (3);
        "#,
    )?;

    // Create vec0 table separately (can't be in execute_batch with other DDL easily)
    conn.execute(
        "CREATE VIRTUAL TABLE IF NOT EXISTS export.vec_chunks USING vec0(embedding float[768])",
        [],
    )?;

    Ok(())
}

fn write_metadata(
    conn: &Connection,
    node_name: &str,
    embedding_model: &str,
    embedding_dimension: usize,
) -> Result<()> {
    let pairs = [
        ("schema_version", "3"),
        ("embedding_model", embedding_model),
        ("node_name", node_name),
    ];

    for (key, value) in &pairs {
        conn.execute(
            "INSERT INTO export.metadata (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
    }

    conn.execute(
        "INSERT INTO export.metadata (key, value) VALUES (?1, ?2)",
        params!["embedding_dimension", embedding_dimension.to_string()],
    )?;

    conn.execute(
        "INSERT INTO export.metadata (key, value) VALUES (?1, ?2)",
        params![
            "exported_at",
            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
        ],
    )?;

    Ok(())
}

fn execute_with_domain_params(
    conn: &Connection,
    query: &str,
    patterns: &[String],
) -> Result<usize> {
    let count = conn.execute(query, rusqlite::params_from_iter(patterns.iter()))?;
    Ok(count)
}

/// Extract domains from a list of seed URLs.
pub fn domains_from_urls(urls: &[String]) -> Vec<String> {
    urls.iter()
        .filter_map(|u| url::Url::parse(u).ok())
        .filter_map(|u| u.host_str().map(|h| h.to_string()))
        .map(|h| h.trim_start_matches("www.").to_string())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect()
}

#[derive(Debug)]
pub struct ExportStats {
    pub pages: usize,
    pub chunks: usize,
    pub vectors: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_domains_from_urls() {
        let urls = vec![
            "https://example.com/page1".to_string(),
            "https://www.example.com/page2".to_string(),
            "https://other.org/page3".to_string(),
        ];
        let mut domains = domains_from_urls(&urls);
        domains.sort();
        assert_eq!(domains, vec!["example.com", "other.org"]);
    }
}
