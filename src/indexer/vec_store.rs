use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use tracing::{debug, info};
use uuid::Uuid;
use zerocopy::AsBytes;

pub struct VecStore<'a> {
    conn: &'a Connection,
}

#[derive(Debug, Clone)]
pub struct IndexedChunk {
    pub id: String,
    pub url: String,
    pub title: String,
    pub chunk_text: String,
    pub chunk_index: usize,
    pub page_id: Uuid,
    pub quality_score: f32,
    pub content_simhash: u64,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub id: String,
    pub url: String,
    pub title: String,
    pub chunk_text: String,
    pub chunk_index: usize,
    pub score: f32,
    pub quality_score: f32,
    pub content_simhash: u64,
}

#[derive(Debug, Clone)]
pub struct VecStoreStats {
    pub chunk_count: u64,
}

impl<'a> VecStore<'a> {
    pub fn new(conn: &'a Connection) -> Result<Self> {
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS chunks (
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

            CREATE INDEX IF NOT EXISTS idx_chunks_url ON chunks(url);
            CREATE INDEX IF NOT EXISTS idx_chunks_page_id ON chunks(page_id);
            "#,
        )?;

        // Create vec0 virtual table for vector search
        self.conn.execute(
            "CREATE VIRTUAL TABLE IF NOT EXISTS vec_chunks USING vec0(embedding float[768])",
            [],
        )?;

        Ok(())
    }

    pub fn upsert_chunks(
        &self,
        chunks: &[IndexedChunk],
        embeddings: &[Vec<f32>],
    ) -> Result<()> {
        if chunks.len() != embeddings.len() {
            return Err(anyhow!(
                "Chunks and embeddings count mismatch: {} vs {}",
                chunks.len(),
                embeddings.len()
            ));
        }

        debug!("Upserting {} chunks to vec_store", chunks.len());

        for (chunk, embedding) in chunks.iter().zip(embeddings.iter()) {
            // Insert chunk metadata
            self.conn.execute(
                r#"
                INSERT INTO chunks (chunk_id, page_id, url, title, chunk_text, chunk_index, quality_score, content_simhash)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ON CONFLICT(chunk_id) DO UPDATE SET
                    page_id = excluded.page_id,
                    url = excluded.url,
                    title = excluded.title,
                    chunk_text = excluded.chunk_text,
                    chunk_index = excluded.chunk_index,
                    quality_score = excluded.quality_score,
                    content_simhash = excluded.content_simhash
                "#,
                params![
                    chunk.id,
                    chunk.page_id.to_string(),
                    chunk.url,
                    chunk.title,
                    chunk.chunk_text,
                    chunk.chunk_index as i64,
                    chunk.quality_score as f64,
                    chunk.content_simhash as i64,
                ],
            )?;

            // Get the rowid for the chunk
            let rowid: i64 = self.conn.query_row(
                "SELECT rowid FROM chunks WHERE chunk_id = ?1",
                params![chunk.id],
                |row| row.get(0),
            )?;

            // Upsert vector embedding (delete + insert since vec0 doesn't support ON CONFLICT)
            let _ = self.conn.execute(
                "DELETE FROM vec_chunks WHERE rowid = ?1",
                params![rowid],
            );
            self.conn.execute(
                "INSERT INTO vec_chunks (rowid, embedding) VALUES (?1, ?2)",
                params![rowid, embedding.as_bytes()],
            )?;
        }

        Ok(())
    }

    pub fn search(&self, embedding: &[f32], limit: usize) -> Result<Vec<SearchResult>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT
                c.chunk_id,
                c.url,
                c.title,
                c.chunk_text,
                c.chunk_index,
                v.distance,
                c.quality_score,
                c.content_simhash
            FROM vec_chunks v
            JOIN chunks c ON c.rowid = v.rowid
            WHERE v.embedding MATCH ?1
            AND k = ?2
            ORDER BY v.distance
            "#,
        )?;

        let results = stmt.query_map(
            params![embedding.as_bytes(), limit as i64],
            |row| {
                let distance: f64 = row.get(5)?;
                // Convert distance to similarity score (1.0 - distance for cosine)
                let score = 1.0 - distance as f32;
                Ok(SearchResult {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    chunk_text: row.get(3)?,
                    chunk_index: row.get::<_, i64>(4)? as usize,
                    score,
                    quality_score: row.get::<_, f64>(6)? as f32,
                    content_simhash: row.get::<_, i64>(7)? as u64,
                })
            },
        )?;

        results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn delete_by_url(&self, url: &str) -> Result<()> {
        // Get rowids to delete from vec_chunks
        let mut stmt = self.conn.prepare(
            "SELECT rowid FROM chunks WHERE url = ?1",
        )?;
        let rowids: Vec<i64> = stmt.query_map(params![url], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        for rowid in &rowids {
            self.conn.execute("DELETE FROM vec_chunks WHERE rowid = ?1", params![rowid])?;
        }
        self.conn.execute("DELETE FROM chunks WHERE url = ?1", params![url])?;

        Ok(())
    }

    pub fn delete_by_domain(&self, domain: &str) -> Result<()> {
        let pattern = format!("%{}%", domain);

        // Get rowids to delete from vec_chunks
        let mut stmt = self.conn.prepare(
            "SELECT rowid FROM chunks WHERE url LIKE ?1",
        )?;
        let rowids: Vec<i64> = stmt.query_map(params![pattern], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        for rowid in &rowids {
            self.conn.execute("DELETE FROM vec_chunks WHERE rowid = ?1", params![rowid])?;
        }
        self.conn.execute("DELETE FROM chunks WHERE url LIKE ?1", params![pattern])?;

        Ok(())
    }

    pub fn delete_all(&self) -> Result<()> {
        self.conn.execute("DELETE FROM vec_chunks", [])?;
        self.conn.execute("DELETE FROM chunks", [])?;
        info!("Deleted all vector chunks");
        Ok(())
    }

    pub fn get_stats(&self) -> Result<VecStoreStats> {
        let chunk_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM chunks",
            [],
            |row| row.get(0),
        )?;

        Ok(VecStoreStats {
            chunk_count: chunk_count as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::ffi::sqlite3_auto_extension;
    use sqlite_vec::sqlite3_vec_init;

    fn setup_test_db() -> Connection {
        unsafe {
            sqlite3_auto_extension(Some(std::mem::transmute(
                sqlite3_vec_init as *const (),
            )));
        }
        let conn = Connection::open_in_memory().unwrap();
        conn
    }

    #[test]
    fn test_vec_store_creation() {
        let conn = setup_test_db();
        let store = VecStore::new(&conn).unwrap();
        let stats = store.get_stats().unwrap();
        assert_eq!(stats.chunk_count, 0);
    }

    #[test]
    fn test_upsert_and_search() {
        let conn = setup_test_db();
        let store = VecStore::new(&conn).unwrap();

        let chunks = vec![
            IndexedChunk {
                id: "chunk-1".to_string(),
                url: "https://example.com/page1".to_string(),
                title: "Page 1".to_string(),
                chunk_text: "This is about Rust programming".to_string(),
                chunk_index: 0,
                page_id: Uuid::new_v4(),
                quality_score: 0.8,
                content_simhash: 12345,
            },
            IndexedChunk {
                id: "chunk-2".to_string(),
                url: "https://example.com/page2".to_string(),
                title: "Page 2".to_string(),
                chunk_text: "This is about Python programming".to_string(),
                chunk_index: 0,
                page_id: Uuid::new_v4(),
                quality_score: 0.7,
                content_simhash: 67890,
            },
        ];

        // 768-dim embeddings
        let emb1: Vec<f32> = {
            let mut v = vec![0.0f32; 768];
            v[0] = 1.0;
            v
        };
        let emb2: Vec<f32> = {
            let mut v = vec![0.0f32; 768];
            v[1] = 1.0;
            v
        };
        let embeddings = vec![emb1.clone(), emb2];

        store.upsert_chunks(&chunks, &embeddings).unwrap();

        let stats = store.get_stats().unwrap();
        assert_eq!(stats.chunk_count, 2);

        // Search with embedding similar to chunk-1
        let results = store.search(&emb1, 2).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].url, "https://example.com/page1");
    }

    #[test]
    fn test_delete_by_url() {
        let conn = setup_test_db();
        let store = VecStore::new(&conn).unwrap();

        let chunks = vec![IndexedChunk {
            id: "chunk-1".to_string(),
            url: "https://example.com/page1".to_string(),
            title: "Page 1".to_string(),
            chunk_text: "Content".to_string(),
            chunk_index: 0,
            page_id: Uuid::new_v4(),
            quality_score: 0.8,
            content_simhash: 0,
        }];
        let embeddings = vec![vec![0.1f32; 768]];

        store.upsert_chunks(&chunks, &embeddings).unwrap();
        assert_eq!(store.get_stats().unwrap().chunk_count, 1);

        store.delete_by_url("https://example.com/page1").unwrap();
        assert_eq!(store.get_stats().unwrap().chunk_count, 0);
    }

    #[test]
    fn test_delete_by_domain() {
        let conn = setup_test_db();
        let store = VecStore::new(&conn).unwrap();

        let chunks = vec![
            IndexedChunk {
                id: "c1".to_string(),
                url: "https://example.com/a".to_string(),
                title: "A".to_string(),
                chunk_text: "A".to_string(),
                chunk_index: 0,
                page_id: Uuid::new_v4(),
                quality_score: 0.5,
                content_simhash: 0,
            },
            IndexedChunk {
                id: "c2".to_string(),
                url: "https://example.com/b".to_string(),
                title: "B".to_string(),
                chunk_text: "B".to_string(),
                chunk_index: 0,
                page_id: Uuid::new_v4(),
                quality_score: 0.5,
                content_simhash: 0,
            },
            IndexedChunk {
                id: "c3".to_string(),
                url: "https://other.com/c".to_string(),
                title: "C".to_string(),
                chunk_text: "C".to_string(),
                chunk_index: 0,
                page_id: Uuid::new_v4(),
                quality_score: 0.5,
                content_simhash: 0,
            },
        ];
        let embeddings = vec![vec![0.1f32; 768], vec![0.2f32; 768], vec![0.3f32; 768]];

        store.upsert_chunks(&chunks, &embeddings).unwrap();
        assert_eq!(store.get_stats().unwrap().chunk_count, 3);

        store.delete_by_domain("example.com").unwrap();
        assert_eq!(store.get_stats().unwrap().chunk_count, 1);
    }
}
