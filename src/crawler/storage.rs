use anyhow::Result;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub struct ContentStorage {
    base_dir: PathBuf,
}

impl ContentStorage {
    pub fn new(base_dir: &Path) -> Result<Self> {
        fs::create_dir_all(base_dir)?;
        Ok(Self {
            base_dir: base_dir.to_path_buf(),
        })
    }

    pub fn store(&self, content: &str) -> Result<String> {
        let hash = self.hash_content(content);
        let path = self.hash_to_path(&hash);

        // Create parent directory if needed
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Only write if file doesn't exist (content-addressed = immutable)
        if !path.exists() {
            fs::write(&path, content)?;
        }

        Ok(hash)
    }

    pub fn exists(&self, hash: &str) -> bool {
        self.hash_to_path(hash).exists()
    }

    pub fn read(&self, hash: &str) -> Result<String> {
        let path = self.hash_to_path(hash);
        Ok(fs::read_to_string(path)?)
    }

    pub fn hash_content(&self, content: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        hex::encode(hasher.finalize())
    }

    fn hash_to_path(&self, hash: &str) -> PathBuf {
        // Use first 2 characters as directory shard
        let (shard, rest) = hash.split_at(2.min(hash.len()));
        self.base_dir.join(shard).join(format!("{}.html", rest))
    }

    pub fn get_stats(&self) -> Result<StorageStats> {
        let mut file_count = 0;
        let mut total_size = 0u64;

        if self.base_dir.exists() {
            for shard_entry in fs::read_dir(&self.base_dir)? {
                let shard_entry = shard_entry?;
                if shard_entry.file_type()?.is_dir() {
                    for file_entry in fs::read_dir(shard_entry.path())? {
                        let file_entry = file_entry?;
                        if file_entry.file_type()?.is_file() {
                            file_count += 1;
                            total_size += file_entry.metadata()?.len();
                        }
                    }
                }
            }
        }

        Ok(StorageStats {
            file_count,
            total_size,
        })
    }
}

#[derive(Debug, Clone)]
pub struct StorageStats {
    pub file_count: usize,
    pub total_size: u64,
}

impl StorageStats {
    pub fn human_readable_size(&self) -> String {
        let size = self.total_size;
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_store_and_read() {
        let dir = tempdir().unwrap();
        let storage = ContentStorage::new(dir.path()).unwrap();

        let content = "<html><body>Hello World</body></html>";
        let hash = storage.store(content).unwrap();

        assert!(storage.exists(&hash));
        assert_eq!(storage.read(&hash).unwrap(), content);
    }

    #[test]
    fn test_content_addressing() {
        let dir = tempdir().unwrap();
        let storage = ContentStorage::new(dir.path()).unwrap();

        let content = "Test content";
        let hash1 = storage.store(content).unwrap();
        let hash2 = storage.store(content).unwrap();

        // Same content = same hash
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_hash_sharding() {
        let dir = tempdir().unwrap();
        let storage = ContentStorage::new(dir.path()).unwrap();

        let hash = storage.store("content").unwrap();
        let path = storage.hash_to_path(&hash);

        // Should be in a subdirectory
        assert!(path.to_string_lossy().contains(&hash[..2]));
    }

    #[test]
    fn test_storage_stats() {
        let dir = tempdir().unwrap();
        let storage = ContentStorage::new(dir.path()).unwrap();

        storage.store("content 1").unwrap();
        storage.store("content 2").unwrap();
        storage.store("content 3").unwrap();

        let stats = storage.get_stats().unwrap();
        assert_eq!(stats.file_count, 3);
        assert!(stats.total_size > 0);
    }
}
