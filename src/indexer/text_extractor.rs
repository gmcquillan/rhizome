use scraper::{Html, Selector};

#[derive(Debug, Clone)]
pub struct ExtractedContent {
    pub title: String,
    pub description: Option<String>,
    pub content: String,
    pub headings: Vec<String>,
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
        }
    }

    pub fn extract(&self, html: &str) -> ExtractedContent {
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

        ExtractedContent {
            title,
            description,
            content,
            headings,
        }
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
        let content = extractor.extract(html);
        assert_eq!(content.title, "Test Page");
    }

    #[test]
    fn test_extract_description() {
        let html =
            r#"<html><head><meta name="description" content="Page description"></head></html>"#;
        let extractor = TextExtractor::new();
        let content = extractor.extract(html);
        assert_eq!(content.description, Some("Page description".to_string()));
    }

    #[test]
    fn test_extract_headings() {
        let html = "<html><body><h1>Main Title</h1><h2>Section</h2><p>Content</p></body></html>";
        let extractor = TextExtractor::new();
        let content = extractor.extract(html);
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
        let content = extractor.extract(html);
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
        let content = extractor.extract(html);
        assert!(content.content.contains("Real content"));
        assert!(!content.content.contains("var x"));
    }

    #[test]
    fn test_clean_whitespace() {
        let html = "<html><body><p>  Multiple   spaces   here  </p></body></html>";
        let extractor = TextExtractor::new();
        let content = extractor.extract(html);
        assert!(!content.content.contains("  "));
    }

    #[test]
    fn test_preserves_paragraph_breaks() {
        let html = "<html><body><article><p>First paragraph.</p><p>Second paragraph.</p></article></body></html>";
        let extractor = TextExtractor::new();
        let result = extractor.extract(html);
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
        let result = extractor.extract(html);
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
        let result = extractor.extract(html);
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
        let result = extractor.extract(html);
        assert!(
            result.content.contains("fn main()"),
            "Expected code preserved, got: {}",
            result.content
        );
    }

    #[test]
    fn test_br_tags_become_newlines() {
        let html = "<html><body><article><p>Line one<br>Line two<br/>Line three</p></article></body></html>";
        let extractor = TextExtractor::new();
        let result = extractor.extract(html);
        assert!(
            result.content.contains("Line one\nLine two\nLine three"),
            "Expected br as newlines, got: {}",
            result.content
        );
    }
}
