use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use crate::indexer::engine::register_sqlite_vec;

/// Metadata about a remote index.
#[derive(Debug, Clone)]
pub struct RemoteIndex {
    pub name: String,
    pub path: PathBuf,
    pub node_name: String,
    pub embedding_model: String,
    pub embedding_dimension: usize,
    pub page_count: usize,
    pub imported_at: String,
}

/// Manages the registry of imported remote indexes.
pub struct RemotesManager {
    remotes_dir: PathBuf,
    registry_path: PathBuf,
}

impl RemotesManager {
    pub fn new(remotes_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(remotes_dir)?;
        let registry_path = remotes_dir.join("remotes.db");
        let mgr = Self {
            remotes_dir: remotes_dir.to_path_buf(),
            registry_path,
        };
        mgr.init_registry()?;
        Ok(mgr)
    }

    fn init_registry(&self) -> Result<()> {
        let conn = Connection::open(&self.registry_path)?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS remotes (
                name TEXT PRIMARY KEY,
                path TEXT NOT NULL,
                node_name TEXT NOT NULL DEFAULT '',
                embedding_model TEXT NOT NULL DEFAULT '',
                embedding_dimension INTEGER NOT NULL DEFAULT 768,
                page_count INTEGER NOT NULL DEFAULT 0,
                imported_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            "#,
        )?;
        Ok(())
    }

    /// Import a remote index file. Copies it into the remotes directory.
    pub fn import(
        &self,
        source_path: &Path,
        name: &str,
        local_embedding_model: &str,
    ) -> Result<RemoteIndex> {
        if !source_path.exists() {
            return Err(anyhow!("Source file not found: {}", source_path.display()));
        }

        // Check if name already exists
        if self.get(name)?.is_some() {
            return Err(anyhow!(
                "Remote '{}' already exists. Remove it first with 'rhizome remotes remove {}'",
                name,
                name
            ));
        }

        // Validate the source DB
        register_sqlite_vec();
        let meta = read_remote_metadata(source_path)?;

        // Warn about embedding model mismatch
        if meta.embedding_model != local_embedding_model {
            warn!(
                "Embedding model mismatch: remote uses '{}', local uses '{}'. \
                 Semantic search on this remote will be disabled; keyword search still works.",
                meta.embedding_model, local_embedding_model
            );
        }

        // Copy the file into remotes directory
        let dest_path = self.remotes_dir.join(format!("{}.db", name));
        std::fs::copy(source_path, &dest_path)?;

        // Count pages
        let conn = Connection::open(&dest_path)?;
        let page_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pages",
            [],
            |row| row.get(0),
        )?;

        // Register in the registry
        let registry = Connection::open(&self.registry_path)?;
        registry.execute(
            r#"INSERT INTO remotes (name, path, node_name, embedding_model, embedding_dimension, page_count)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#,
            params![
                name,
                dest_path.to_str().unwrap_or(""),
                meta.node_name,
                meta.embedding_model,
                meta.embedding_dimension as i64,
                page_count,
            ],
        )?;

        let remote = RemoteIndex {
            name: name.to_string(),
            path: dest_path,
            node_name: meta.node_name,
            embedding_model: meta.embedding_model,
            embedding_dimension: meta.embedding_dimension,
            page_count: page_count as usize,
            imported_at: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        };

        info!("Imported remote '{}' ({} pages)", name, page_count);
        Ok(remote)
    }

    /// List all registered remote indexes.
    pub fn list(&self) -> Result<Vec<RemoteIndex>> {
        let conn = Connection::open(&self.registry_path)?;
        let mut stmt = conn.prepare(
            "SELECT name, path, node_name, embedding_model, embedding_dimension, page_count, imported_at FROM remotes ORDER BY name",
        )?;

        let results = stmt.query_map([], |row| {
            Ok(RemoteIndex {
                name: row.get(0)?,
                path: PathBuf::from(row.get::<_, String>(1)?),
                node_name: row.get(2)?,
                embedding_model: row.get(3)?,
                embedding_dimension: row.get::<_, i64>(4)? as usize,
                page_count: row.get::<_, i64>(5)? as usize,
                imported_at: row.get(6)?,
            })
        })?;

        results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Get a specific remote by name.
    pub fn get(&self, name: &str) -> Result<Option<RemoteIndex>> {
        let conn = Connection::open(&self.registry_path)?;
        let result = conn.query_row(
            "SELECT name, path, node_name, embedding_model, embedding_dimension, page_count, imported_at FROM remotes WHERE name = ?1",
            params![name],
            |row| {
                Ok(RemoteIndex {
                    name: row.get(0)?,
                    path: PathBuf::from(row.get::<_, String>(1)?),
                    node_name: row.get(2)?,
                    embedding_model: row.get(3)?,
                    embedding_dimension: row.get::<_, i64>(4)? as usize,
                    page_count: row.get::<_, i64>(5)? as usize,
                    imported_at: row.get(6)?,
                })
            },
        );

        match result {
            Ok(r) => Ok(Some(r)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Remove a remote index.
    pub fn remove(&self, name: &str) -> Result<bool> {
        let remote = match self.get(name)? {
            Some(r) => r,
            None => return Ok(false),
        };

        // Delete the file
        if remote.path.exists() {
            std::fs::remove_file(&remote.path)?;
        }

        // Remove from registry
        let conn = Connection::open(&self.registry_path)?;
        conn.execute("DELETE FROM remotes WHERE name = ?1", params![name])?;

        info!("Removed remote '{}'", name);
        Ok(true)
    }
}

/// Metadata read from a remote index file.
struct RemoteMeta {
    node_name: String,
    embedding_model: String,
    embedding_dimension: usize,
}

fn read_remote_metadata(path: &Path) -> Result<RemoteMeta> {
    let conn = Connection::open(path)?;

    // Check that required tables exist
    let has_pages: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='pages'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|c| c > 0)
        .unwrap_or(false);

    if !has_pages {
        return Err(anyhow!(
            "Not a valid Rhizome index: missing 'pages' table"
        ));
    }

    // Read metadata if available
    let has_metadata: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='metadata'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|c| c > 0)
        .unwrap_or(false);

    if has_metadata {
        let get_meta = |key: &str| -> String {
            conn.query_row(
                "SELECT value FROM metadata WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .unwrap_or_default()
        };

        let dim_str = get_meta("embedding_dimension");
        let dim = dim_str.parse().unwrap_or(768);

        Ok(RemoteMeta {
            node_name: get_meta("node_name"),
            embedding_model: get_meta("embedding_model"),
            embedding_dimension: dim,
        })
    } else {
        // Legacy index without metadata — assume defaults
        Ok(RemoteMeta {
            node_name: String::new(),
            embedding_model: "unknown".to_string(),
            embedding_dimension: 768,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remotes_manager_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = RemotesManager::new(dir.path()).unwrap();
        let remotes = mgr.list().unwrap();
        assert!(remotes.is_empty());
    }

    #[test]
    fn test_get_nonexistent() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = RemotesManager::new(dir.path()).unwrap();
        assert!(mgr.get("nonexistent").unwrap().is_none());
    }
}
