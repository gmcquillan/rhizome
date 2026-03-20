use anyhow::{bail, Result};
use rusqlite::{params, Connection};

use crate::crawler::DomainScope;

#[derive(Debug, Clone)]
pub struct Profile {
    pub id: i64,
    pub name: String,
    pub depth: u32,
    pub scope: String,
    pub rate_limit: f64,
    pub concurrency: usize,
    pub created_at: String,
    pub updated_at: String,
}

impl Profile {
    pub fn domain_scope(&self) -> Result<DomainScope> {
        match self.scope.as_str() {
            "same-host" => Ok(DomainScope::SameHost),
            "same-domain" => Ok(DomainScope::SameDomain),
            "any" => Ok(DomainScope::Any),
            other => bail!("Invalid scope '{}'. Must be same-host, same-domain, or any", other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Seed {
    pub id: i64,
    pub profile_id: i64,
    pub url: String,
    pub created_at: String,
}

pub fn validate_scope(scope: &str) -> Result<()> {
    match scope {
        "same-host" | "same-domain" | "any" => Ok(()),
        other => bail!("Invalid scope '{}'. Must be same-host, same-domain, or any", other),
    }
}

pub struct SeedlistManager {
    conn: Connection,
}

impl SeedlistManager {
    pub fn new(conn: Connection) -> Self {
        Self { conn }
    }

    pub fn get_or_create_profile(&self, name: &str) -> Result<Profile> {
        self.conn.execute(
            "INSERT OR IGNORE INTO profiles (name) VALUES (?1)",
            params![name],
        )?;
        self.get_profile(name)?
            .ok_or_else(|| anyhow::anyhow!("Failed to create profile '{}'", name))
    }

    pub fn get_profile(&self, name: &str) -> Result<Option<Profile>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, depth, scope, rate_limit, concurrency, created_at, updated_at FROM profiles WHERE name = ?1",
        )?;
        let mut rows = stmt.query_map(params![name], |row| {
            Ok(Profile {
                id: row.get(0)?,
                name: row.get(1)?,
                depth: row.get(2)?,
                scope: row.get(3)?,
                rate_limit: row.get(4)?,
                concurrency: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    pub fn list_profiles(&self) -> Result<Vec<Profile>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, depth, scope, rate_limit, concurrency, created_at, updated_at FROM profiles ORDER BY name",
        )?;
        let profiles = stmt
            .query_map([], |row| {
                Ok(Profile {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    depth: row.get(2)?,
                    scope: row.get(3)?,
                    rate_limit: row.get(4)?,
                    concurrency: row.get(5)?,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(profiles)
    }

    pub fn delete_profile(&self, name: &str) -> Result<bool> {
        let count = self
            .conn
            .execute("DELETE FROM profiles WHERE name = ?1", params![name])?;
        Ok(count > 0)
    }

    pub fn update_profile_config(
        &self,
        name: &str,
        depth: Option<u32>,
        scope: Option<&str>,
        rate_limit: Option<f64>,
        concurrency: Option<usize>,
    ) -> Result<bool> {
        if let Some(s) = scope {
            validate_scope(s)?;
        }

        let profile = match self.get_profile(name)? {
            Some(p) => p,
            None => return Ok(false),
        };

        let new_depth = depth.unwrap_or(profile.depth);
        let new_scope = scope.unwrap_or(&profile.scope).to_string();
        let new_rate_limit = rate_limit.unwrap_or(profile.rate_limit);
        let new_concurrency = concurrency.unwrap_or(profile.concurrency);

        self.conn.execute(
            "UPDATE profiles SET depth = ?1, scope = ?2, rate_limit = ?3, concurrency = ?4, updated_at = datetime('now') WHERE name = ?5",
            params![new_depth, new_scope, new_rate_limit, new_concurrency, name],
        )?;

        Ok(true)
    }

    pub fn add_seeds(&self, profile_name: &str, urls: &[String]) -> Result<usize> {
        let profile = self.get_or_create_profile(profile_name)?;
        let mut count = 0;
        for url in urls {
            let inserted = self.conn.execute(
                "INSERT OR IGNORE INTO seeds (profile_id, url) VALUES (?1, ?2)",
                params![profile.id, url],
            )?;
            count += inserted;
        }
        Ok(count)
    }

    pub fn remove_seeds(&self, profile_name: &str, urls: &[String]) -> Result<usize> {
        let profile = match self.get_profile(profile_name)? {
            Some(p) => p,
            None => return Ok(0),
        };
        let mut count = 0;
        for url in urls {
            let deleted = self.conn.execute(
                "DELETE FROM seeds WHERE profile_id = ?1 AND url = ?2",
                params![profile.id, url],
            )?;
            count += deleted;
        }
        Ok(count)
    }

    pub fn list_seeds(&self, profile_name: &str) -> Result<Vec<Seed>> {
        let profile = match self.get_profile(profile_name)? {
            Some(p) => p,
            None => bail!("Profile '{}' not found", profile_name),
        };
        let mut stmt = self.conn.prepare(
            "SELECT id, profile_id, url, created_at FROM seeds WHERE profile_id = ?1 ORDER BY url",
        )?;
        let seeds = stmt
            .query_map(params![profile.id], |row| {
                Ok(Seed {
                    id: row.get(0)?,
                    profile_id: row.get(1)?,
                    url: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(seeds)
    }

    pub fn get_profile_with_seeds(&self, name: &str) -> Result<Option<(Profile, Vec<String>)>> {
        let profile = match self.get_profile(name)? {
            Some(p) => p,
            None => return Ok(None),
        };
        let mut stmt = self.conn.prepare(
            "SELECT url FROM seeds WHERE profile_id = ?1 ORDER BY url",
        )?;
        let urls: Vec<String> = stmt
            .query_map(params![profile.id], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Some((profile, urls)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_seeds_db;
    use tempfile::tempdir;

    fn setup() -> (SeedlistManager, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("seeds.db");
        let conn = init_seeds_db(&db_path).unwrap();
        (SeedlistManager::new(conn), dir)
    }

    #[test]
    fn test_profile_crud() {
        let (mgr, _dir) = setup();

        // Create
        let profile = mgr.get_or_create_profile("docs").unwrap();
        assert_eq!(profile.name, "docs");
        assert_eq!(profile.depth, 3);
        assert_eq!(profile.scope, "same-domain");

        // Get
        let fetched = mgr.get_profile("docs").unwrap().unwrap();
        assert_eq!(fetched.id, profile.id);

        // List
        mgr.get_or_create_profile("blog").unwrap();
        let profiles = mgr.list_profiles().unwrap();
        assert_eq!(profiles.len(), 2);

        // Delete
        assert!(mgr.delete_profile("docs").unwrap());
        assert!(!mgr.delete_profile("nonexistent").unwrap());
        assert!(mgr.get_profile("docs").unwrap().is_none());
    }

    #[test]
    fn test_delete_cascade() {
        let (mgr, _dir) = setup();
        mgr.add_seeds("docs", &["https://docs.rs".into()]).unwrap();
        assert_eq!(mgr.list_seeds("docs").unwrap().len(), 1);

        mgr.delete_profile("docs").unwrap();
        // Profile gone, so list_seeds should fail
        assert!(mgr.list_seeds("docs").is_err());
    }

    #[test]
    fn test_seed_crud() {
        let (mgr, _dir) = setup();

        // Add
        let count = mgr
            .add_seeds("docs", &["https://a.com".into(), "https://b.com".into()])
            .unwrap();
        assert_eq!(count, 2);

        // Dedup on re-add
        let count = mgr
            .add_seeds("docs", &["https://a.com".into(), "https://c.com".into()])
            .unwrap();
        assert_eq!(count, 1); // only c.com is new

        // List
        let seeds = mgr.list_seeds("docs").unwrap();
        assert_eq!(seeds.len(), 3);

        // Remove
        let removed = mgr
            .remove_seeds("docs", &["https://a.com".into(), "https://b.com".into()])
            .unwrap();
        assert_eq!(removed, 2);
        assert_eq!(mgr.list_seeds("docs").unwrap().len(), 1);
    }

    #[test]
    fn test_partial_config_update() {
        let (mgr, _dir) = setup();
        mgr.get_or_create_profile("docs").unwrap();

        // Update only depth
        mgr.update_profile_config("docs", Some(5), None, None, None)
            .unwrap();
        let p = mgr.get_profile("docs").unwrap().unwrap();
        assert_eq!(p.depth, 5);
        assert_eq!(p.scope, "same-domain"); // unchanged

        // Update scope and concurrency
        mgr.update_profile_config("docs", None, Some("same-host"), None, Some(8))
            .unwrap();
        let p = mgr.get_profile("docs").unwrap().unwrap();
        assert_eq!(p.depth, 5); // unchanged
        assert_eq!(p.scope, "same-host");
        assert_eq!(p.concurrency, 8);
    }

    #[test]
    fn test_scope_validation() {
        assert!(validate_scope("same-host").is_ok());
        assert!(validate_scope("same-domain").is_ok());
        assert!(validate_scope("any").is_ok());
        assert!(validate_scope("invalid").is_err());
    }

    #[test]
    fn test_domain_scope_conversion() {
        let (mgr, _dir) = setup();
        mgr.get_or_create_profile("test").unwrap();

        let p = mgr.get_profile("test").unwrap().unwrap();
        assert!(matches!(p.domain_scope().unwrap(), DomainScope::SameDomain));

        mgr.update_profile_config("test", None, Some("same-host"), None, None)
            .unwrap();
        let p = mgr.get_profile("test").unwrap().unwrap();
        assert!(matches!(p.domain_scope().unwrap(), DomainScope::SameHost));
    }

    #[test]
    fn test_get_profile_with_seeds() {
        let (mgr, _dir) = setup();
        mgr.add_seeds("docs", &["https://b.com".into(), "https://a.com".into()])
            .unwrap();

        let (profile, urls) = mgr.get_profile_with_seeds("docs").unwrap().unwrap();
        assert_eq!(profile.name, "docs");
        assert_eq!(urls, vec!["https://a.com", "https://b.com"]); // sorted

        // Nonexistent profile
        assert!(mgr.get_profile_with_seeds("nope").unwrap().is_none());
    }

    #[test]
    fn test_update_nonexistent_profile() {
        let (mgr, _dir) = setup();
        assert!(!mgr
            .update_profile_config("nope", Some(5), None, None, None)
            .unwrap());
    }

    #[test]
    fn test_invalid_scope_update() {
        let (mgr, _dir) = setup();
        mgr.get_or_create_profile("test").unwrap();
        assert!(mgr
            .update_profile_config("test", None, Some("invalid"), None, None)
            .is_err());
    }
}
