use scraper::{Html, Selector};
use std::collections::HashSet;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainScope {
    SameHost,   // Exact host match
    SameDomain, // Allow subdomains
    Any,        // Follow all links
}

pub struct LinkExtractor {
    scope: DomainScope,
    seed_hosts: HashSet<String>,
    seed_domains: HashSet<String>,
}

impl LinkExtractor {
    pub fn new(scope: DomainScope, seed_urls: &[String]) -> Self {
        let mut seed_hosts = HashSet::new();
        let mut seed_domains = HashSet::new();

        for url in seed_urls {
            if let Ok(parsed) = Url::parse(url) {
                if let Some(host) = parsed.host_str() {
                    seed_hosts.insert(host.to_lowercase());
                    seed_domains.insert(extract_domain(host));
                }
            }
        }

        Self {
            scope,
            seed_hosts,
            seed_domains,
        }
    }

    pub fn extract_links(&self, html: &str, base_url: &str) -> Vec<String> {
        let document = Html::parse_document(html);
        let selector = Selector::parse("a[href]").unwrap();
        let base = match Url::parse(base_url) {
            Ok(u) => u,
            Err(_) => return Vec::new(),
        };

        let mut links = HashSet::new();

        for element in document.select(&selector) {
            if let Some(href) = element.value().attr("href") {
                if let Some(url) = self.resolve_and_filter(&base, href) {
                    links.insert(url);
                }
            }
        }

        links.into_iter().collect()
    }

    pub fn extract_links_with_anchors(&self, html: &str, base_url: &str) -> Vec<(String, Option<String>)> {
        let document = Html::parse_document(html);
        let selector = Selector::parse("a[href]").unwrap();
        let base = match Url::parse(base_url) {
            Ok(u) => u,
            Err(_) => return Vec::new(),
        };

        let mut seen = HashSet::new();
        let mut pairs = Vec::new();

        for element in document.select(&selector) {
            if let Some(href) = element.value().attr("href") {
                if let Some(url) = self.resolve_and_filter(&base, href) {
                    if seen.insert(url.clone()) {
                        let anchor = element.text().collect::<String>();
                        let anchor = anchor.trim().to_string();
                        let anchor = if anchor.is_empty() { None } else { Some(anchor) };
                        pairs.push((url, anchor));
                    }
                }
            }
        }

        pairs
    }

    pub fn has_noindex(&self, html: &str) -> bool {
        let document = Html::parse_document(html);

        // Check meta robots tag
        let meta_selector = Selector::parse("meta[name='robots']").unwrap();
        for element in document.select(&meta_selector) {
            if let Some(content) = element.value().attr("content") {
                let content_lower = content.to_lowercase();
                if content_lower.contains("noindex") {
                    return true;
                }
            }
        }

        // Check X-Robots-Tag in meta (some sites use this)
        let xrobots_selector = Selector::parse("meta[http-equiv='X-Robots-Tag']").unwrap();
        for element in document.select(&xrobots_selector) {
            if let Some(content) = element.value().attr("content") {
                let content_lower = content.to_lowercase();
                if content_lower.contains("noindex") {
                    return true;
                }
            }
        }

        false
    }

    fn resolve_and_filter(&self, base: &Url, href: &str) -> Option<String> {
        let href = href.trim();

        // Skip empty, javascript, mailto, tel links
        if href.is_empty()
            || href.starts_with('#')
            || href.starts_with("javascript:")
            || href.starts_with("mailto:")
            || href.starts_with("tel:")
            || href.starts_with("data:")
        {
            return None;
        }

        // Resolve relative URL
        let resolved = base.join(href).ok()?;

        // Only crawl HTTP(S)
        if resolved.scheme() != "http" && resolved.scheme() != "https" {
            return None;
        }

        // Apply scope filter
        let host = resolved.host_str()?.to_lowercase();

        match self.scope {
            DomainScope::SameHost => {
                if !self.seed_hosts.contains(&host) {
                    return None;
                }
            }
            DomainScope::SameDomain => {
                let domain = extract_domain(&host);
                if !self.seed_domains.contains(&domain) {
                    return None;
                }
            }
            DomainScope::Any => {}
        }

        // Skip common non-content extensions
        let path = resolved.path().to_lowercase();
        let skip_extensions = [
            ".jpg", ".jpeg", ".png", ".gif", ".svg", ".webp", ".ico", ".pdf", ".doc", ".docx",
            ".xls", ".xlsx", ".ppt", ".pptx", ".zip", ".tar", ".gz", ".rar", ".7z", ".mp3", ".mp4",
            ".avi", ".mov", ".wmv", ".flv", ".css", ".js", ".json", ".xml", ".rss", ".atom",
            ".woff", ".woff2", ".ttf", ".eot",
        ];

        for ext in skip_extensions {
            if path.ends_with(ext) {
                return None;
            }
        }

        // Skip junk URLs that are never worth crawling
        if is_junk_url(resolved.as_str()) {
            return None;
        }

        Some(resolved.to_string())
    }
}

/// Check if a URL matches patterns known to be low-value for crawling.
/// These are filtered out before entering the frontier, saving crawl budget.
fn is_junk_url(url: &str) -> bool {
    let path = match Url::parse(url) {
        Ok(u) => u.path().to_lowercase(),
        Err(_) => return false,
    };

    // Authentication and account pages
    let never_crawl = [
        "/login",
        "/logout",
        "/register",
        "/signup",
        "/sign-up",
        "/sign-in",
        "/signin",
        "/forgot",
        "/reset-password",
        "/settings",
        "/preferences",
        "/account",
        "/submit",
        "/flag",
        "/reply",
        "/vote",
        "/upvote",
        "/downvote",
        "/report",
    ];

    for pat in &never_crawl {
        if path.starts_with(pat) || path.contains(&format!("/{}", pat.trim_start_matches('/'))) {
            return true;
        }
    }

    // Outbound redirect/tracking URLs (e.g. fark.com/goto/12345)
    let redirect_patterns = ["/goto/", "/out/", "/redirect/", "/click/", "/exit/"];

    for pat in &redirect_patterns {
        if path.contains(pat) {
            return true;
        }
    }

    // Comment permalinks with sub-comment IDs (e.g. /comments/14012364/185595896)
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() >= 3
        && segments[0] == "comments"
        && segments[1].chars().all(|c| c.is_ascii_digit())
        && segments[2].chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }

    // Query-string patterns indicating non-content pages
    if let Ok(parsed) = Url::parse(url) {
        let query = parsed.query().unwrap_or("");
        let junk_params = [
            "action=edit",
            "action=login",
            "returnto=",
            "redirect=",
            "tt=voteresults",
            "startid=",
        ];
        for param in &junk_params {
            if query.contains(param) {
                return true;
            }
        }
    }

    false
}

fn extract_domain(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() >= 2 {
        // Handle common TLDs with two parts (co.uk, com.au, etc.)
        let common_two_part_tlds = ["co.uk", "com.au", "co.nz", "co.jp", "com.br", "org.uk"];
        let last_two = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);

        if common_two_part_tlds.contains(&last_two.as_str()) && parts.len() >= 3 {
            format!(
                "{}.{}.{}",
                parts[parts.len() - 3],
                parts[parts.len() - 2],
                parts[parts.len() - 1]
            )
        } else {
            last_two
        }
    } else {
        host.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_links() {
        let html = concat!(
            "<html><body>",
            r#"<a href="/page1">Page 1</a>"#,
            r#"<a href="https://example.com/page2">Page 2</a>"#,
            r#"<a href="https://other.com/page3">Other</a>"#,
            r#"<a href="javascript:void(0)">JS</a>"#,
            r#"<a href="mailto:test@example.com">Email</a>"#,
            "</body></html>"
        );

        let extractor =
            LinkExtractor::new(DomainScope::SameHost, &["https://example.com/".to_string()]);

        let links = extractor.extract_links(html, "https://example.com/start");

        assert!(links.contains(&"https://example.com/page1".to_string()));
        assert!(links.contains(&"https://example.com/page2".to_string()));
        assert!(!links.iter().any(|l| l.contains("other.com")));
        assert!(!links.iter().any(|l| l.contains("javascript")));
        assert!(!links.iter().any(|l| l.contains("mailto")));
    }

    #[test]
    fn test_domain_scope() {
        let html = concat!(
            r#"<a href="https://blog.example.com/post">Blog</a>"#,
            r#"<a href="https://example.com/page">Main</a>"#,
            r#"<a href="https://other.com/page">Other</a>"#
        );

        // Same domain - should include subdomain
        let extractor = LinkExtractor::new(
            DomainScope::SameDomain,
            &["https://example.com/".to_string()],
        );
        let links = extractor.extract_links(html, "https://example.com/");
        assert!(links.iter().any(|l| l.contains("blog.example.com")));
        assert!(links.iter().any(|l| l.contains("example.com/page")));
        assert!(!links.iter().any(|l| l.contains("other.com")));

        // Same host - should not include subdomain
        let extractor =
            LinkExtractor::new(DomainScope::SameHost, &["https://example.com/".to_string()]);
        let links = extractor.extract_links(html, "https://example.com/");
        assert!(!links.iter().any(|l| l.contains("blog.example.com")));
        assert!(links.iter().any(|l| l.contains("example.com/page")));
    }

    #[test]
    fn test_noindex_detection() {
        let html_with_noindex = concat!(
            "<html><head>",
            r#"<meta name="robots" content="noindex, nofollow">"#,
            "</head><body>Content</body></html>"
        );

        let html_without_noindex = concat!(
            "<html><head>",
            r#"<meta name="robots" content="index, follow">"#,
            "</head><body>Content</body></html>"
        );

        let extractor = LinkExtractor::new(DomainScope::Any, &[]);

        assert!(extractor.has_noindex(html_with_noindex));
        assert!(!extractor.has_noindex(html_without_noindex));
    }

    #[test]
    fn test_extract_links_with_anchors() {
        let html = concat!(
            "<html><body>",
            r#"<a href="/page1">First Page</a>"#,
            r#"<a href="https://example.com/page2">Second Page</a>"#,
            r#"<a href="https://other.com/page3">Other Site</a>"#,
            "</body></html>"
        );

        let extractor =
            LinkExtractor::new(DomainScope::SameHost, &["https://example.com/".to_string()]);

        let pairs = extractor.extract_links_with_anchors(html, "https://example.com/");

        // page1 should be present with correct anchor
        let page1 = pairs
            .iter()
            .find(|(url, _)| url == "https://example.com/page1");
        assert!(page1.is_some(), "page1 should be extracted");
        assert_eq!(page1.unwrap().1.as_deref(), Some("First Page"));

        // page2 should be present with correct anchor
        let page2 = pairs
            .iter()
            .find(|(url, _)| url == "https://example.com/page2");
        assert!(page2.is_some(), "page2 should be extracted");
        assert_eq!(page2.unwrap().1.as_deref(), Some("Second Page"));

        // other.com should be filtered out
        assert!(
            !pairs.iter().any(|(url, _)| url.contains("other.com")),
            "other.com should be filtered out"
        );
    }

    #[test]
    fn test_extract_domain() {
        assert_eq!(extract_domain("www.example.com"), "example.com");
        assert_eq!(extract_domain("blog.example.co.uk"), "example.co.uk");
        assert_eq!(extract_domain("example.com"), "example.com");
    }

    #[test]
    fn test_is_junk_url() {
        // Auth/account pages
        assert!(is_junk_url("https://example.com/login"));
        assert!(is_junk_url("https://example.com/settings"));
        assert!(is_junk_url("https://example.com/register"));
        assert!(is_junk_url("https://example.com/submit"));
        assert!(is_junk_url("https://example.com/forgot"));

        // Redirect/tracking URLs
        assert!(is_junk_url("https://www.fark.com/goto/14012788"));
        assert!(is_junk_url("https://example.com/out/12345"));
        assert!(is_junk_url("https://example.com/redirect/somewhere"));

        // Query-string junk
        assert!(is_junk_url("https://wiki.example.com/page?action=edit"));
        assert!(is_junk_url("https://example.com/page?action=login"));

        // Vote result and pagination variants
        assert!(is_junk_url("https://www.fark.com/comments/14011916/Ceiling-man?startid=185588254&tt=voteresults0"));
        assert!(is_junk_url("https://www.fark.com/comments/14011916/Ceiling-man?startid=185588254"));

        // Comment permalinks (two numeric segments after /comments/)
        assert!(is_junk_url("https://www.fark.com/comments/14012364/185595896"));
        assert!(is_junk_url("https://www.fark.com/comments/14011882/185589358"));

        // Valid content URLs should pass
        assert!(!is_junk_url("https://example.com/article/great-post"));
        assert!(!is_junk_url("https://example.com/"));
        assert!(!is_junk_url("https://example.com/topic/science"));
        assert!(!is_junk_url("https://example.com/comments/12345"));
        assert!(!is_junk_url("https://www.fark.com/comments/14011916/Some-headline-text"));
        assert!(!is_junk_url("https://news.ycombinator.com/item?id=12345"));
    }

    #[test]
    fn test_junk_urls_filtered_from_links() {
        let html = concat!(
            "<html><body>",
            r#"<a href="/article/good">Good</a>"#,
            r#"<a href="/goto/12345">Redirect</a>"#,
            r#"<a href="/login">Login</a>"#,
            r#"<a href="/topic/tech">Tech</a>"#,
            "</body></html>"
        );

        let extractor =
            LinkExtractor::new(DomainScope::SameHost, &["https://example.com/".to_string()]);
        let links = extractor.extract_links(html, "https://example.com/");

        assert!(links.iter().any(|l| l.contains("/article/good")));
        assert!(links.iter().any(|l| l.contains("/topic/tech")));
        assert!(!links.iter().any(|l| l.contains("/goto/")));
        assert!(!links.iter().any(|l| l.contains("/login")));
    }
}
