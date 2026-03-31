use scraper::{Html, Selector};

#[derive(Debug, Clone)]
pub struct ExtractedContent {
    pub title: String,
    pub description: Option<String>,
    pub content: String,
    pub headings: Vec<String>,
    pub quality_score: f32,
    pub link_count: usize,
    pub paragraph_count: usize,
}

/// Tags that should have a double newline (paragraph break) after them
const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "blockquote",
    "figure",
    "figcaption",
    "details",
    "summary",
];

/// Tags that should have a single newline after them
const LINE_BREAK_TAGS: &[&str] = &[
    "br", "li", "dt", "dd", "tr", "h1", "h2", "h3", "h4", "h5", "h6",
];

/// Tags whose content should be preserved verbatim (whitespace-significant)
const PREFORMATTED_TAGS: &[&str] = &["pre", "code"];

pub struct TextExtractor {
    title_selector: Selector,
    description_selector: Selector,
    heading_selectors: Vec<Selector>,
    content_selectors: Vec<Selector>,
    boilerplate_selectors: Vec<Selector>,
    link_selector: Selector,
    paragraph_selector: Selector,
}

impl TextExtractor {
    pub fn new() -> Self {
        Self {
            title_selector: Selector::parse("title").unwrap(),
            description_selector: Selector::parse("meta[name='description']").unwrap(),
            heading_selectors: vec![
                Selector::parse("h1").unwrap(),
                Selector::parse("h2").unwrap(),
                Selector::parse("h3").unwrap(),
            ],
            content_selectors: vec![
                Selector::parse("article").unwrap(),
                Selector::parse("main").unwrap(),
                Selector::parse("[role='main']").unwrap(),
                Selector::parse(".content").unwrap(),
                Selector::parse("#content").unwrap(),
                Selector::parse(".post").unwrap(),
                Selector::parse(".article").unwrap(),
            ],
            boilerplate_selectors: vec![
                Selector::parse("nav").unwrap(),
                Selector::parse("header").unwrap(),
                Selector::parse("footer").unwrap(),
                Selector::parse("aside").unwrap(),
                Selector::parse(".nav").unwrap(),
                Selector::parse(".navigation").unwrap(),
                Selector::parse(".menu").unwrap(),
                Selector::parse(".sidebar").unwrap(),
                Selector::parse(".footer").unwrap(),
                Selector::parse(".header").unwrap(),
                Selector::parse(".advertisement").unwrap(),
                Selector::parse(".ad").unwrap(),
                Selector::parse(".ads").unwrap(),
                Selector::parse("[role='navigation']").unwrap(),
                Selector::parse("[role='banner']").unwrap(),
                Selector::parse("[role='contentinfo']").unwrap(),
                Selector::parse("script").unwrap(),
                Selector::parse("style").unwrap(),
                Selector::parse("noscript").unwrap(),
            ],
            link_selector: Selector::parse("a").unwrap(),
            paragraph_selector: Selector::parse("p").unwrap(),
        }
    }

    pub fn extract(&self, html: &str, url: &str) -> ExtractedContent {
        let document = Html::parse_document(html);

        // Extract title
        let title = document
            .select(&self.title_selector)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .unwrap_or_default();

        // Extract meta description
        let description = document
            .select(&self.description_selector)
            .next()
            .and_then(|el| el.value().attr("content"))
            .map(|s| s.trim().to_string());

        // Extract headings
        let mut headings = Vec::new();
        for selector in &self.heading_selectors {
            for element in document.select(selector) {
                let text = element.text().collect::<String>().trim().to_string();
                if !text.is_empty() {
                    headings.push(text);
                }
            }
        }

        // Extract main content
        let content = self.extract_content(&document);

        // Count content elements for quality scoring
        let (link_count, paragraph_count) = self.count_content_elements(&document);

        // Compute quality score
        let quality_score = Self::compute_quality_score(
            content.len(),
            link_count,
            &headings,
            paragraph_count,
        );

        // Apply URL-based penalty
        let url_penalty = Self::url_quality_penalty(url);
        let quality_score = quality_score * url_penalty;

        ExtractedContent {
            title,
            description,
            content,
            headings,
            quality_score,
            link_count,
            paragraph_count,
        }
    }

    /// Count <a> and <p> elements within the content root.
    fn count_content_elements(&self, document: &Html) -> (usize, usize) {
        // Find the content root (same logic as extract_content)
        let content_root: Option<scraper::ElementRef> = self
            .content_selectors
            .iter()
            .flat_map(|sel| document.select(sel))
            .next()
            .or_else(|| {
                Selector::parse("body")
                    .ok()
                    .and_then(|sel| document.select(&sel).next())
            });

        match content_root {
            Some(root) => {
                let links = root.select(&self.link_selector).count();
                let paragraphs = root.select(&self.paragraph_selector).count();
                (links, paragraphs)
            }
            None => (0, 0),
        }
    }

    /// Compute a quality score from 0.0 to 1.0 based on content signals.
    fn compute_quality_score(
        content_len: usize,
        link_count: usize,
        headings: &[String],
        paragraph_count: usize,
    ) -> f32 {
        let len = content_len as f64;

        // Length score (weight 0.35): rewards substantive content, diminishing returns
        let length_score = 1.0 - (-len / 2000.0).exp();

        // Link density score (weight 0.30): links per 1000 chars
        // No content = no signal, treat as neutral-low
        let link_density = if len > 0.0 {
            (link_count as f64) / (len / 1000.0)
        } else {
            20.0 // No content means no useful text, penalize
        };
        let link_density_score = if link_density <= 5.0 {
            1.0
        } else if link_density <= 20.0 {
            1.0 - (link_density - 5.0) / 15.0
        } else {
            0.0
        };

        // Heading score (weight 0.15): 1-10 headings is ideal
        let heading_count = headings.len();
        let heading_score = if heading_count == 0 {
            0.3
        } else if heading_count <= 10 {
            1.0
        } else {
            // Decay for excessive headings
            (10.0 / heading_count as f64).min(1.0)
        };

        // Paragraph score (weight 0.20): paragraphs per 1000 chars
        let para_density = if len > 0.0 {
            (paragraph_count as f64) / (len / 1000.0)
        } else {
            0.0
        };
        let paragraph_score = if (0.5..=8.0).contains(&para_density) {
            1.0
        } else if para_density < 0.5 {
            (para_density / 0.5).min(1.0)
        } else {
            // para_density > 8.0
            (8.0 / para_density).min(1.0)
        };

        let combined = 0.35 * length_score
            + 0.30 * link_density_score
            + 0.15 * heading_score
            + 0.20 * paragraph_score;

        combined as f32
    }

    /// Compute a URL-based quality multiplier.
    /// Values < 1.0 penalize low-value pages (chrome, settings, pagination).
    /// Values > 1.0 boost high-value pages (root/hub URLs).
    pub fn url_quality_penalty(url: &str) -> f32 {
        let parsed = match url::Url::parse(url) {
            Ok(u) => u,
            Err(_) => return 1.0,
        };

        let path = parsed.path().to_lowercase();
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

        // Helper: check if any path segment matches a set of keywords
        let has_segment = |keywords: &[&str]| -> bool {
            segments.iter().any(|s| keywords.contains(s))
        };

        // Near-zero value pages (should_index_url catches most, but penalize
        // any that slip through via partial matches)
        if has_segment(&["settings", "login", "register", "submit", "forgot"]) {
            return 0.2;
        }

        // Site chrome: legal, policy, terms
        let chrome_keywords = ["policy", "policies", "privacy-policy", "terms", "legal", "farq"];
        if has_segment(&chrome_keywords) {
            return 0.3;
        }

        // Newsletter/subscribe pages
        if has_segment(&["newsletter", "email-newsletter", "subscribe"]) {
            return 0.3;
        }

        // FAQ/help/about pages
        if has_segment(&["faq", "help", "about"]) {
            return 0.4;
        }

        // User profile pages (very low content value for search)
        if has_segment(&["user", "users", "profile"]) {
            // Allow /user/blog or similar content sub-paths
            if !has_segment(&["blog", "posts", "articles"]) {
                return 0.4;
            }
        }

        // Author listing pages
        if has_segment(&["author", "authors"]) {
            return 0.5;
        }

        // Tag/category/label/archive listing pages (path-based)
        let listing_keywords = [
            "tag", "tags", "category", "categories", "label", "labels",
            "archive", "archives",
        ];
        if has_segment(&listing_keywords) {
            return 0.5;
        }

        // Blog-about-the-site (soft penalty — some blogs are real content)
        if has_segment(&["blog"]) {
            return 0.5;
        }

        // Query-param-based penalties (parsed, case-insensitive)
        if let Some(query) = parsed.query() {
            let query_lower = query.to_lowercase();

            // Pagination parameters
            let pagination_params = ["p=", "page=", "after=", "offset=", "from="];
            if pagination_params.iter().any(|p| {
                query_lower.split('&').any(|pair| pair.starts_with(p))
            }) {
                return 0.5;
            }

            // Sort/order variants (near-duplicate listing views)
            if query_lower.split('&').any(|pair| {
                pair.starts_with("order=") || pair.starts_with("sort=")
                    || pair.starts_with("orderby=") || pair.starts_with("sortby=")
            }) {
                return 0.5;
            }

            // Tag/filter query params
            if query_lower.split('&').any(|pair| {
                pair.starts_with("tag=") || pair.starts_with("filter=")
                    || pair.starts_with("label=") || pair.starts_with("category=")
            }) {
                return 0.6;
            }

            // Comment thread pages (moderate value)
            if query_lower.split('&').any(|pair| pair.starts_with("id=")) && has_segment(&["item"]) {
                return 0.7;
            }
        }

        // Path-based pagination: /page/N
        if segments.len() >= 2 {
            if let Some(pos) = segments.iter().position(|&s| s == "page") {
                if segments.get(pos + 1).is_some_and(|s| s.chars().all(|c| c.is_ascii_digit())) {
                    return 0.5;
                }
            }
        }

        // Depth/path-based boost: root and hub pages rank higher
        if path == "/" || path.is_empty() {
            return 1.2;
        }
        if segments.len() == 1 {
            return 1.1; // Hub page boost
        }

        // Default: no penalty, no boost
        1.0
    }

    fn extract_content(&self, document: &Html) -> String {
        // First, try to find main content areas
        for selector in &self.content_selectors {
            let elements: Vec<_> = document.select(selector).collect();
            if !elements.is_empty() {
                let mut content = String::new();
                for element in elements {
                    let text = self.extract_text_from_element(element);
                    if !text.is_empty() {
                        if !content.is_empty() {
                            content.push_str("\n\n");
                        }
                        content.push_str(&text);
                    }
                }
                if !content.is_empty() {
                    return content;
                }
            }
        }

        // Fall back to body content, excluding boilerplate
        if let Ok(body_selector) = Selector::parse("body") {
            if let Some(body) = document.select(&body_selector).next() {
                return self.extract_text_from_element(body);
            }
        }

        String::new()
    }

    fn extract_text_from_element(&self, element: scraper::ElementRef) -> String {
        let mut parts: Vec<String> = Vec::new();
        self.collect_text_recursive(element, &mut parts, false);
        let joined = parts.join("");
        self.clean_text_preserving_structure(&joined)
    }

    fn collect_text_recursive(
        &self,
        element: scraper::ElementRef,
        parts: &mut Vec<String>,
        in_preformatted: bool,
    ) {
        // Skip boilerplate elements
        if self.is_boilerplate(element) {
            return;
        }

        let tag_name = element.value().name();
        let is_pre = PREFORMATTED_TAGS.contains(&tag_name);
        let currently_preformatted = in_preformatted || is_pre;

        for child in element.children() {
            if let Some(text) = child.value().as_text() {
                let text_str = text.text.as_ref();
                if currently_preformatted {
                    // Preserve whitespace in pre/code blocks
                    parts.push(text_str.to_string());
                } else {
                    let trimmed = text_str.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !trimmed.is_empty() {
                        parts.push(trimmed);
                    }
                }
            } else if let Some(child_element) = scraper::ElementRef::wrap(child) {
                let child_tag = child_element.value().name();

                // Handle br tags
                if child_tag == "br" {
                    parts.push("\n".to_string());
                    continue;
                }

                // Skip boilerplate children
                if self.is_boilerplate(child_element) {
                    continue;
                }

                self.collect_text_recursive(child_element, parts, currently_preformatted);

                // Add appropriate whitespace after block/line elements
                if BLOCK_TAGS.contains(&child_tag) {
                    parts.push("\n\n".to_string());
                } else if LINE_BREAK_TAGS.contains(&child_tag) {
                    parts.push("\n".to_string());
                } else if !currently_preformatted {
                    parts.push(" ".to_string());
                }
            }
        }
    }

    fn is_boilerplate(&self, element: scraper::ElementRef) -> bool {
        self.boilerplate_selectors
            .iter()
            .any(|sel| sel.matches(&element))
    }

    /// Normalize whitespace while preserving intentional newlines.
    /// - Collapse runs of spaces/tabs to single space
    /// - Collapse 3+ newlines to double newline
    /// - Trim trailing whitespace per line
    fn clean_text_preserving_structure(&self, text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut consecutive_newlines = 0;
        let mut prev_was_space = false;

        for ch in text.chars() {
            if ch == '\n' {
                consecutive_newlines += 1;
                prev_was_space = false;
                if consecutive_newlines <= 2 {
                    result.push('\n');
                }
            } else if ch.is_whitespace() {
                consecutive_newlines = 0;
                if !prev_was_space {
                    result.push(' ');
                    prev_was_space = true;
                }
            } else {
                consecutive_newlines = 0;
                prev_was_space = false;
                result.push(ch);
            }
        }

        result.trim().to_string()
    }
}

impl Default for TextExtractor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_title() {
        let html = "<html><head><title>Test Page</title></head><body></body></html>";
        let extractor = TextExtractor::new();
        let content = extractor.extract(html, "https://example.com/article");
        assert_eq!(content.title, "Test Page");
    }

    #[test]
    fn test_extract_description() {
        let html =
            r#"<html><head><meta name="description" content="Page description"></head></html>"#;
        let extractor = TextExtractor::new();
        let content = extractor.extract(html, "https://example.com/article");
        assert_eq!(content.description, Some("Page description".to_string()));
    }

    #[test]
    fn test_extract_headings() {
        let html = "<html><body><h1>Main Title</h1><h2>Section</h2><p>Content</p></body></html>";
        let extractor = TextExtractor::new();
        let content = extractor.extract(html, "https://example.com/article");
        assert!(content.headings.contains(&"Main Title".to_string()));
        assert!(content.headings.contains(&"Section".to_string()));
    }

    #[test]
    fn test_extract_article_content() {
        let html = concat!(
            "<html><body>",
            "<nav>Navigation</nav>",
            "<article><p>Main content here</p></article>",
            "<footer>Footer</footer>",
            "</body></html>"
        );
        let extractor = TextExtractor::new();
        let content = extractor.extract(html, "https://example.com/article");
        assert!(content.content.contains("Main content"));
        assert!(!content.content.contains("Navigation"));
        assert!(!content.content.contains("Footer"));
    }

    #[test]
    fn test_strip_scripts() {
        let html = concat!(
            "<html><body>",
            "<p>Real content</p>",
            "<script>var x = 1;</script>",
            "</body></html>"
        );
        let extractor = TextExtractor::new();
        let content = extractor.extract(html, "https://example.com/article");
        assert!(content.content.contains("Real content"));
        assert!(!content.content.contains("var x"));
    }

    #[test]
    fn test_clean_whitespace() {
        let html = "<html><body><p>  Multiple   spaces   here  </p></body></html>";
        let extractor = TextExtractor::new();
        let content = extractor.extract(html, "https://example.com/article");
        assert!(!content.content.contains("  "));
    }

    #[test]
    fn test_preserves_paragraph_breaks() {
        let html = "<html><body><article><p>First paragraph.</p><p>Second paragraph.</p></article></body></html>";
        let extractor = TextExtractor::new();
        let result = extractor.extract(html, "https://example.com/article");
        assert!(
            result
                .content
                .contains("First paragraph.\n\nSecond paragraph."),
            "Expected paragraph break, got: {}",
            result.content
        );
    }

    #[test]
    fn test_preserves_list_items() {
        let html = "<html><body><article><ul><li>Item one</li><li>Item two</li><li>Item three</li></ul></article></body></html>";
        let extractor = TextExtractor::new();
        let result = extractor.extract(html, "https://example.com/article");
        assert!(
            result.content.contains("Item one\n"),
            "Expected list items on separate lines, got: {}",
            result.content
        );
    }

    #[test]
    fn test_preserves_heading_breaks() {
        let html = "<html><body><article><h2>Section Title</h2><p>Content here.</p></article></body></html>";
        let extractor = TextExtractor::new();
        let result = extractor.extract(html, "https://example.com/article");
        assert!(
            result.content.contains("Section Title\n"),
            "Expected newline after heading, got: {}",
            result.content
        );
    }

    #[test]
    fn test_preserves_code_blocks() {
        let html = "<html><body><article><pre><code>fn main() {\n    println!(\"hello\");\n}</code></pre></article></body></html>";
        let extractor = TextExtractor::new();
        let result = extractor.extract(html, "https://example.com/article");
        assert!(
            result.content.contains("fn main()"),
            "Expected code preserved, got: {}",
            result.content
        );
    }

    #[test]
    fn test_quality_score_good_article() {
        let html = concat!(
            "<html><body><article>",
            "<h1>Climate Change</h1>",
            "<h2>Introduction</h2>",
            "<p>This is a substantive article about climate change with real content. ",
            "It contains multiple paragraphs of prose discussing important topics.</p>",
            "<p>The second paragraph continues the discussion with more detail about ",
            "renewable energy sources and their impact on the environment.</p>",
            "<p>A third paragraph adds depth to the article with analysis and data.</p>",
            "<h2>Conclusion</h2>",
            "<p>In conclusion, this article demonstrates good content quality.</p>",
            "</article></body></html>"
        );
        let extractor = TextExtractor::new();
        let content = extractor.extract(html, "https://example.com/article");
        assert!(
            content.quality_score > 0.5,
            "Good article should score > 0.5, got {}",
            content.quality_score
        );
    }

    #[test]
    fn test_quality_score_link_dump() {
        // Simulate a listing page with many links and little prose
        let mut html = String::from("<html><body><article>");
        for i in 0..50 {
            html.push_str(&format!("<a href='/page/{}'>Link {}</a> ", i, i));
        }
        html.push_str("</article></body></html>");
        let extractor = TextExtractor::new();
        let content = extractor.extract(&html, "https://example.com/article");
        assert!(
            content.quality_score < 0.5,
            "Link dump should score < 0.5, got {}",
            content.quality_score
        );
    }

    #[test]
    fn test_quality_score_empty_content() {
        let score = TextExtractor::compute_quality_score(0, 0, &[], 0);
        assert!(score < 0.2, "Empty content should score very low, got {}", score);
    }

    #[test]
    fn test_br_tags_become_newlines() {
        let html = "<html><body><article><p>Line one<br>Line two<br/>Line three</p></article></body></html>";
        let extractor = TextExtractor::new();
        let result = extractor.extract(html, "https://example.com/article");
        assert!(
            result.content.contains("Line one\nLine two\nLine three"),
            "Expected br as newlines, got: {}",
            result.content
        );
    }

    #[test]
    fn test_url_penalty_listing_page() {
        let penalty = TextExtractor::url_quality_penalty("https://tildes.net/?order=votes");
        assert!(penalty < 1.0, "Listing URL should be penalized, got {}", penalty);
        assert!(penalty >= 0.3, "Penalty shouldn't be too harsh, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_tag_page() {
        let penalty = TextExtractor::url_quality_penalty("https://tildes.net/?tag=linux");
        assert!(penalty < 1.0, "Tag page should be penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_user_profile() {
        let penalty = TextExtractor::url_quality_penalty("https://news.ycombinator.com/user?id=foo");
        assert!(penalty <= 0.5, "User profile should be heavily penalized, got {}", penalty);
        // /profile/ path variant
        let penalty = TextExtractor::url_quality_penalty("https://example.com/profile/someone");
        assert!(penalty <= 0.5, "Profile page should be penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_pagination() {
        let penalty = TextExtractor::url_quality_penalty("https://example.com/page?p=2");
        assert!(penalty < 1.0, "Query pagination should be penalized, got {}", penalty);
        // Path-based pagination: /page/2
        let penalty = TextExtractor::url_quality_penalty("https://example.com/blog/page/3");
        assert!(penalty < 1.0, "Path pagination should be penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_tag_category_paths() {
        let penalty = TextExtractor::url_quality_penalty("https://example.com/tag/rust");
        assert!(penalty <= 0.5, "Tag path should be penalized, got {}", penalty);
        let penalty = TextExtractor::url_quality_penalty("https://example.com/category/tech");
        assert!(penalty <= 0.5, "Category path should be penalized, got {}", penalty);
        let penalty = TextExtractor::url_quality_penalty("https://example.com/archives/2024");
        assert!(penalty <= 0.5, "Archive path should be penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_case_insensitive() {
        let penalty = TextExtractor::url_quality_penalty("https://example.com/Settings/Profile");
        assert!(penalty <= 0.3, "Case should not matter, got {}", penalty);
        let penalty = TextExtractor::url_quality_penalty("https://example.com/TAG/Rust");
        assert!(penalty <= 0.5, "Case should not matter for tags, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_author_page() {
        let penalty = TextExtractor::url_quality_penalty("https://example.com/author/jane");
        assert!(penalty <= 0.5, "Author page should be penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_article() {
        let penalty = TextExtractor::url_quality_penalty("https://example.com/2024/my-article");
        assert!((penalty - 1.0).abs() < f32::EPSILON, "Clean article URL should not be penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_blog_post() {
        let penalty = TextExtractor::url_quality_penalty("https://example.com/blog/my-article");
        assert!(penalty < 1.0, "Blog URL should be softly penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_settings() {
        let penalty = TextExtractor::url_quality_penalty("https://tildes.net/settings/filters");
        assert!(penalty <= 0.3, "Settings page should be heavily penalized, got {}", penalty);
    }

    #[test]
    fn test_url_penalty_chrome_pages() {
        assert!(TextExtractor::url_quality_penalty("https://example.com/policies/privacy-policy") <= 0.3);
        assert!(TextExtractor::url_quality_penalty("https://example.com/terms") <= 0.3);
        assert!(TextExtractor::url_quality_penalty("https://fark.com/farq/legal") <= 0.3);
        assert!(TextExtractor::url_quality_penalty("https://example.com/newsletter") <= 0.3);
        assert!(TextExtractor::url_quality_penalty("https://example.com/faq") <= 0.4);
        assert!(TextExtractor::url_quality_penalty("https://example.com/about") <= 0.4);
    }

    #[test]
    fn test_url_boost_root() {
        let score = TextExtractor::url_quality_penalty("https://techmeme.com/");
        assert!(score > 1.0, "Root URL should be boosted, got {}", score);
    }

    #[test]
    fn test_url_boost_hub() {
        let score = TextExtractor::url_quality_penalty("https://fark.com/politics");
        assert!(score > 1.0, "Single-segment hub URL should be boosted, got {}", score);
    }
}
