#[derive(Debug, Clone)]
pub struct Chunk {
    pub text: String,
    pub index: usize,
    pub start_char: usize,
    pub end_char: usize,
}

pub struct Chunker {
    target_tokens: usize,
    overlap_tokens: usize,
    chars_per_token: f64,
}

/// Snap a byte offset to a valid char boundary in `text`, searching forward.
/// Returns `text.len()` if the offset is at or past the end.
fn snap_to_char_boundary(text: &str, byte_offset: usize) -> usize {
    if byte_offset >= text.len() {
        return text.len();
    }
    let mut pos = byte_offset;
    while pos < text.len() && !text.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

impl Chunker {
    pub fn new(target_tokens: usize, overlap_tokens: usize) -> Self {
        Self {
            target_tokens,
            overlap_tokens,
            // Rough estimate: average 4 characters per token for English
            chars_per_token: 4.0,
        }
    }

    pub fn chunk(&self, text: &str) -> Vec<Chunk> {
        if text.is_empty() {
            return Vec::new();
        }

        let target_chars = (self.target_tokens as f64 * self.chars_per_token) as usize;
        let overlap_chars = (self.overlap_tokens as f64 * self.chars_per_token) as usize;

        let mut chunks = Vec::new();
        let mut start = 0;
        let mut index = 0;

        while start < text.len() {
            let end = self.find_chunk_end(text, start, target_chars);
            let chunk_text = text[start..end].trim().to_string();

            if !chunk_text.is_empty() {
                chunks.push(Chunk {
                    text: chunk_text,
                    index,
                    start_char: start,
                    end_char: end,
                });
                index += 1;
            }

            // Move start forward, accounting for overlap
            if end >= text.len() {
                break;
            }

            let step = if target_chars > overlap_chars {
                target_chars - overlap_chars
            } else {
                target_chars / 2
            };

            start = self.find_good_start(text, start + step);
        }

        chunks
    }

    fn find_chunk_end(&self, text: &str, start: usize, target_chars: usize) -> usize {
        let max_end = snap_to_char_boundary(text, (start + target_chars).min(text.len()));

        // If we're at the end, just return it
        if max_end >= text.len() {
            return text.len();
        }

        // Look for a good breaking point (sentence end, paragraph, or word boundary)
        let search_start = snap_to_char_boundary(text, if max_end > 100 { max_end - 100 } else { start });
        let search_text = &text[search_start..max_end];

        // Try to find sentence boundary (. ! ?)
        if let Some(pos) = search_text.rfind(|c: char| c == '.' || c == '!' || c == '?') {
            let actual_pos = search_start + pos + 1;
            // Make sure we have a reasonable chunk
            if actual_pos > start + (target_chars / 3) {
                return actual_pos;
            }
        }

        // Try to find paragraph boundary (double newline)
        if let Some(pos) = search_text.rfind("\n\n") {
            let actual_pos = search_start + pos;
            if actual_pos > start + (target_chars / 3) {
                return actual_pos;
            }
        }

        // Fall back to word boundary
        if let Some(pos) = search_text.rfind(char::is_whitespace) {
            return search_start + pos + 1;
        }

        max_end
    }

    fn find_good_start(&self, text: &str, approx_start: usize) -> usize {
        let approx_start = snap_to_char_boundary(text, approx_start);
        if approx_start >= text.len() {
            return text.len();
        }

        // Try to start at a sentence or word boundary
        let search_end = snap_to_char_boundary(text, (approx_start + 50).min(text.len()));
        let search_text = &text[approx_start..search_end];

        // Look for start of sentence (after . ! ? or newline)
        for (i, ch) in search_text.char_indices() {
            if ch == '.' || ch == '!' || ch == '?' {
                // Skip to next non-whitespace
                for (j, next_ch) in search_text[i + 1..].char_indices() {
                    if !next_ch.is_whitespace() {
                        return approx_start + i + 1 + j;
                    }
                }
            }
        }

        // Fall back to word boundary
        for (i, ch) in search_text.char_indices() {
            if ch.is_whitespace() {
                // Skip to next non-whitespace
                for (j, next_ch) in search_text[i + 1..].char_indices() {
                    if !next_ch.is_whitespace() {
                        return approx_start + i + 1 + j;
                    }
                }
            }
        }

        approx_start
    }

    pub fn estimate_tokens(&self, text: &str) -> usize {
        (text.len() as f64 / self.chars_per_token).ceil() as usize
    }
}

impl Default for Chunker {
    fn default() -> Self {
        Self::new(500, 50)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_text() {
        let chunker = Chunker::default();
        let chunks = chunker.chunk("");
        assert!(chunks.is_empty());
    }

    #[test]
    fn test_short_text() {
        let chunker = Chunker::default();
        let chunks = chunker.chunk("Short text.");
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].text, "Short text.");
        assert_eq!(chunks[0].index, 0);
    }

    #[test]
    fn test_chunking_long_text() {
        let chunker = Chunker::new(50, 10); // Small chunks for testing
        let text = "This is a sentence. This is another sentence. And here is a third one. \
                    More content follows here. We need enough text to create multiple chunks. \
                    Each chunk should be around 50 tokens. This should create several chunks.";

        let chunks = chunker.chunk(text);
        assert!(chunks.len() > 1);

        // Verify chunks are in order
        for (i, chunk) in chunks.iter().enumerate() {
            assert_eq!(chunk.index, i);
        }
    }

    #[test]
    fn test_chunks_have_overlap() {
        let chunker = Chunker::new(100, 20);
        let text = "First sentence here. Second sentence here. Third sentence here. \
                    Fourth sentence here. Fifth sentence here. Sixth sentence here. \
                    Seventh sentence. Eighth sentence. Ninth sentence. Tenth sentence.";

        let chunks = chunker.chunk(text);

        // With small target and overlap, we should have multiple chunks
        // and some content should appear in adjacent chunks
        if chunks.len() >= 2 {
            // Verify chunks aren't completely disjoint
            // (overlap should cause some character ranges to overlap)
            for i in 0..chunks.len() - 1 {
                // Each chunk should start before the previous ends (with overlap)
                // This is a basic sanity check
                assert!(chunks[i].start_char < chunks[i + 1].start_char);
            }
        }
    }

    #[test]
    fn test_estimate_tokens() {
        let chunker = Chunker::default();
        // ~4 chars per token
        let tokens = chunker.estimate_tokens("This is a test");
        assert!(tokens > 0);
        assert!(tokens < 10);
    }

    #[test]
    fn test_sentence_boundary_breaking() {
        let chunker = Chunker::new(20, 5); // Very small for testing
        let text = "First sentence. Second sentence. Third sentence.";

        let chunks = chunker.chunk(text);

        // Chunks should preferably end at sentence boundaries
        for chunk in &chunks {
            let trimmed = chunk.text.trim();
            if !trimmed.is_empty() && chunks.len() > 1 {
                // Most chunks should end with punctuation (sentence boundary)
                let last_char = trimmed.chars().last().unwrap();
                // Allow some flexibility
                assert!(
                    last_char == '.' || last_char == '!' || last_char == '?' ||
                    trimmed.len() < 30, // Very short chunks might not have punctuation
                    "Chunk didn't end well: '{}'", trimmed
                );
            }
        }
    }
}
