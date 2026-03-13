use scraper::{Html, Selector};

#[derive(Debug, Clone)]
pub struct ExtractedContent {
    pub title: String,
    pub description: Option<String>,
    pub content: String,
    pub headings: Vec<String>,
}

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
                    let text = self.extract_text_from_element(element, document);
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
        if let Some(body_selector) = Selector::parse("body").ok() {
            if let Some(body) = document.select(&body_selector).next() {
                return self.extract_text_from_element(body, document);
            }
        }

        String::new()
    }

    fn extract_text_from_element(
        &self,
        element: scraper::ElementRef,
        _document: &Html,
    ) -> String {
        let mut text_parts = Vec::new();

        self.collect_text_recursive(element, &mut text_parts);

        // Join and clean up
        let text = text_parts.join(" ");
        self.clean_text(&text)
    }

    fn collect_text_recursive(
        &self,
        element: scraper::ElementRef,
        parts: &mut Vec<String>,
    ) {
        // Skip boilerplate elements
        for selector in &self.boilerplate_selectors {
            if selector.matches(&element) {
                return;
            }
        }

        for child in element.children() {
            if let Some(text) = child.value().as_text() {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            } else if let Some(child_element) = scraper::ElementRef::wrap(child) {
                self.collect_text_recursive(child_element, parts);
            }
        }
    }

    fn clean_text(&self, text: &str) -> String {
        // Normalize whitespace
        let mut result = String::new();
        let mut prev_was_space = true;

        for ch in text.chars() {
            if ch.is_whitespace() {
                if !prev_was_space {
                    result.push(' ');
                    prev_was_space = true;
                }
            } else {
                result.push(ch);
                prev_was_space = false;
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
        let html = r#"<html><head><meta name="description" content="Page description"></head></html>"#;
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
}
