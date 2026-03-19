use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
pub struct RobotsRule {
    pub user_agent: String,
    pub disallow: Vec<String>,
    pub allow: Vec<String>,
    pub crawl_delay: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ParsedRobots {
    pub rules: Vec<RobotsRule>,
    pub default_crawl_delay: Option<f64>,
}

impl ParsedRobots {
    pub fn parse(content: &str) -> Self {
        let mut rules = Vec::new();
        let mut current_user_agents: Vec<String> = Vec::new();
        let mut current_disallow: Vec<String> = Vec::new();
        let mut current_allow: Vec<String> = Vec::new();
        let mut current_crawl_delay: Option<f64> = None;
        let mut default_crawl_delay: Option<f64> = None;

        for line in content.lines() {
            let line = line.trim();

            // Skip empty lines and comments
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            let lower = line.to_lowercase();

            if lower.starts_with("user-agent:") {
                // If we have accumulated rules, save them
                if !current_user_agents.is_empty()
                    && (!current_disallow.is_empty() || !current_allow.is_empty())
                {
                    for ua in &current_user_agents {
                        rules.push(RobotsRule {
                            user_agent: ua.clone(),
                            disallow: current_disallow.clone(),
                            allow: current_allow.clone(),
                            crawl_delay: current_crawl_delay,
                        });
                        if ua == "*" {
                            default_crawl_delay = current_crawl_delay;
                        }
                    }
                    current_disallow.clear();
                    current_allow.clear();
                    current_crawl_delay = None;
                    current_user_agents.clear();
                }

                let ua = line[11..].trim().to_string();
                current_user_agents.push(ua);
            } else if lower.starts_with("disallow:") {
                let path = line[9..].trim().to_string();
                if !path.is_empty() {
                    current_disallow.push(path);
                }
            } else if lower.starts_with("allow:") {
                let path = line[6..].trim().to_string();
                if !path.is_empty() {
                    current_allow.push(path);
                }
            } else if lower.starts_with("crawl-delay:") {
                if let Ok(delay) = line[12..].trim().parse::<f64>() {
                    current_crawl_delay = Some(delay);
                }
            }
        }

        // Save any remaining rules
        if !current_user_agents.is_empty() {
            for ua in &current_user_agents {
                rules.push(RobotsRule {
                    user_agent: ua.clone(),
                    disallow: current_disallow.clone(),
                    allow: current_allow.clone(),
                    crawl_delay: current_crawl_delay,
                });
                if ua == "*" {
                    default_crawl_delay = current_crawl_delay;
                }
            }
        }

        Self {
            rules,
            default_crawl_delay,
        }
    }

    pub fn is_allowed(&self, path: &str, user_agent: &str) -> bool {
        // Find matching rule (most specific user-agent match)
        let matching_rule = self.find_matching_rule(user_agent);

        match matching_rule {
            Some(rule) => {
                // Check allow rules first (they take precedence for more specific matches)
                for allow in &rule.allow {
                    if path_matches(path, allow) {
                        return true;
                    }
                }

                // Check disallow rules
                for disallow in &rule.disallow {
                    if path_matches(path, disallow) {
                        return false;
                    }
                }

                true
            }
            None => true, // No matching rules = allowed
        }
    }

    pub fn get_crawl_delay(&self, user_agent: &str) -> Option<f64> {
        self.find_matching_rule(user_agent)
            .and_then(|r| r.crawl_delay)
            .or(self.default_crawl_delay)
    }

    fn find_matching_rule(&self, user_agent: &str) -> Option<&RobotsRule> {
        let ua_lower = user_agent.to_lowercase();

        // First try exact match
        for rule in &self.rules {
            if rule.user_agent.to_lowercase() == ua_lower {
                return Some(rule);
            }
        }

        // Try prefix match (e.g., "Googlebot" matches "Googlebot/2.1")
        for rule in &self.rules {
            let rule_ua_lower = rule.user_agent.to_lowercase();
            if ua_lower.starts_with(&rule_ua_lower)
                || rule_ua_lower.starts_with(ua_lower.split('/').next().unwrap_or(""))
            {
                return Some(rule);
            }
        }

        // Fall back to wildcard
        self.rules.iter().find(|r| r.user_agent == "*")
    }
}

fn path_matches(path: &str, pattern: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }

    // Check for end anchor
    let (pattern, must_end) = if let Some(stripped) = pattern.strip_suffix('$') {
        (stripped, true)
    } else {
        (pattern, false)
    };

    // Handle wildcard patterns
    if pattern.contains('*') {
        let parts: Vec<&str> = pattern.split('*').collect();
        let mut remaining = path;

        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() {
                continue;
            }

            if i == 0 {
                // First part must match at start
                if !remaining.starts_with(part) {
                    return false;
                }
                remaining = &remaining[part.len()..];
            } else {
                // Other parts can match anywhere
                match remaining.find(part) {
                    Some(pos) => remaining = &remaining[pos + part.len()..],
                    None => return false,
                }
            }
        }

        // If must_end, remaining should be empty (unless last part was empty from trailing *)
        if must_end && !remaining.is_empty() && !pattern.ends_with('*') {
            return false;
        }
        return true;
    }

    // Handle simple patterns (no wildcard)
    if must_end {
        return path == pattern;
    }

    // Simple prefix match
    path.starts_with(pattern)
}

#[derive(Debug)]
struct CachedRobots {
    parsed: ParsedRobots,
    expires_at: DateTime<Utc>,
}

pub struct RobotsCache {
    cache: Arc<RwLock<HashMap<String, CachedRobots>>>,
    ttl_hours: i64,
}

impl RobotsCache {
    pub fn new(ttl_hours: i64) -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            ttl_hours,
        }
    }

    pub fn get(&self, domain: &str) -> Option<ParsedRobots> {
        let cache = self.cache.read().unwrap();
        cache.get(domain).and_then(|entry| {
            if entry.expires_at > Utc::now() {
                Some(entry.parsed.clone())
            } else {
                None
            }
        })
    }

    pub fn set(&self, domain: &str, content: Option<&str>) {
        let parsed = content
            .map(ParsedRobots::parse)
            .unwrap_or_else(|| ParsedRobots {
                rules: Vec::new(),
                default_crawl_delay: None,
            });

        let expires_at = Utc::now() + Duration::hours(self.ttl_hours);

        let mut cache = self.cache.write().unwrap();
        cache.insert(domain.to_string(), CachedRobots { parsed, expires_at });
    }

    pub fn load_from_db(&self, conn: &Connection) -> Result<()> {
        let mut stmt = conn.prepare(
            "SELECT domain, content, crawl_delay, expires_at FROM robots_cache WHERE expires_at > datetime('now')"
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(3)?,
            ))
        })?;

        let mut cache = self.cache.write().unwrap();
        for row in rows {
            let (domain, content, expires_at_str) = row?;
            if let Ok(expires_at) = DateTime::parse_from_rfc3339(&expires_at_str) {
                let parsed = content
                    .as_deref()
                    .map(ParsedRobots::parse)
                    .unwrap_or_else(|| ParsedRobots {
                        rules: Vec::new(),
                        default_crawl_delay: None,
                    });

                cache.insert(
                    domain,
                    CachedRobots {
                        parsed,
                        expires_at: expires_at.with_timezone(&Utc),
                    },
                );
            }
        }

        Ok(())
    }

    pub fn save_to_db(&self, conn: &Connection, domain: &str, content: Option<&str>) -> Result<()> {
        let expires_at = Utc::now() + Duration::hours(self.ttl_hours);
        let crawl_delay = content
            .map(ParsedRobots::parse)
            .and_then(|p| p.default_crawl_delay);

        conn.execute(
            "INSERT OR REPLACE INTO robots_cache (domain, content, crawl_delay, expires_at) VALUES (?1, ?2, ?3, ?4)",
            (domain, content, crawl_delay, expires_at.to_rfc3339()),
        )?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_robots() {
        let content = r#"
User-agent: Googlebot
Disallow: /private/
Allow: /private/public/
Crawl-delay: 2

User-agent: *
Disallow: /admin/
"#;

        let parsed = ParsedRobots::parse(content);
        assert_eq!(parsed.rules.len(), 2);

        // Check Googlebot rule
        assert!(parsed.is_allowed("/public/", "Googlebot/2.1"));
        assert!(!parsed.is_allowed("/private/secret", "Googlebot/2.1"));
        assert!(parsed.is_allowed("/private/public/page", "Googlebot/2.1"));

        // Check crawl delay
        assert_eq!(parsed.get_crawl_delay("Googlebot/2.1"), Some(2.0));

        // Check wildcard rule
        assert!(!parsed.is_allowed("/admin/", "RandomBot"));
        assert!(parsed.is_allowed("/public/", "RandomBot"));
    }

    #[test]
    fn test_path_matching() {
        assert!(path_matches("/foo/bar", "/foo/"));
        assert!(!path_matches("/bar/foo", "/foo/"));
        assert!(path_matches("/foo/bar", "/foo/*"));
        assert!(path_matches("/page.html", "/*.html$"));
        assert!(!path_matches("/page.html.bak", "/*.html$"));
    }

    #[test]
    fn test_cache() {
        let cache = RobotsCache::new(24);

        cache.set("example.com", Some("User-agent: *\nDisallow: /private/"));

        let parsed = cache.get("example.com").unwrap();
        assert!(!parsed.is_allowed("/private/secret", "TestBot"));
        assert!(parsed.is_allowed("/public/", "TestBot"));
    }
}
