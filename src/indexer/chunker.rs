#[derive(Debug, Clone)]
pub struct Chunk {
    pub text: String,
    pub index: usize,
    pub start_char: usize,
    pub end_char: usize,
}

/// Content-defined chunker using a Gear rolling hash.
///
/// Boundaries are derived from the bytes themselves rather than from position,
/// so editing one paragraph perturbs only the chunk containing it instead of
/// shifting every boundary after it. That locality is what makes per-chunk
/// hashing (and therefore incremental re-embedding) worth anything.
pub struct Chunker {
    min_bytes: usize,
    max_bytes: usize,
    chars_per_token: f64,
}

/// Gear table, built at compile time with splitmix64 so it is reproducible
/// across builds — a different table would re-chunk the entire corpus.
const fn gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut i = 0usize;
    while i < 256 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
}

static GEAR: [u64; 256] = gear_table();

/// 11 mask bits → one boundary every ~2048 bytes on random input.
/// The bits sit high (32..42) because `hash = (hash << 1) ^ GEAR[b]` only
/// mixes the last k+1 bytes into bit k; masking high bits gives the hash a
/// ~43-byte window instead of letting the final byte decide alone.
const BOUNDARY_MASK: u64 = 0x0000_07FF_0000_0000;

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
    pub fn new(min_bytes: usize, max_bytes: usize) -> Self {
        assert!(min_bytes > 0 && max_bytes >= min_bytes);
        Self {
            min_bytes,
            max_bytes,
            // Rough estimate: average 4 characters per token for English
            chars_per_token: 4.0,
        }
    }

    pub fn chunk(&self, text: &str) -> Vec<Chunk> {
        if text.is_empty() {
            return Vec::new();
        }

        let bytes = text.as_bytes();
        let mut chunks = Vec::new();
        let mut cursor = 0usize;
        // Start of the region no emitted chunk covers yet. It trails `cursor`
        // only while leading whitespace is being carried forward.
        let mut pending_start = 0usize;
        let mut index = 0usize;

        while cursor < bytes.len() {
            let end = self.find_boundary(text, cursor);
            let trimmed = text[pending_start..end].trim();

            if !trimmed.is_empty() {
                chunks.push(Chunk {
                    text: trimmed.to_string(),
                    index,
                    start_char: pending_start,
                    end_char: end,
                });
                index += 1;
                pending_start = end;
            } else if let Some(last) = chunks.last_mut() {
                // Whitespace-only tail: extend the previous chunk's span so
                // the chunks stay contiguous and cover the whole document.
                last.end_char = end;
                pending_start = end;
            }
            // Whitespace-only *lead*, with no previous chunk to absorb it:
            // leave `pending_start` behind so the first real chunk still
            // covers from byte 0 rather than silently dropping the span.

            cursor = end;
        }

        chunks
    }

    /// First cut at or after `start + min_bytes` where the rolling hash hits
    /// the boundary mask, clamped to `max_bytes` and to a char boundary.
    fn find_boundary(&self, text: &str, start: usize) -> usize {
        let bytes = text.as_bytes();
        let len = bytes.len();

        // Saturating: `max_bytes` may legitimately be near usize::MAX, and the
        // clamp to `len` happens after the add.
        let hard_max = snap_to_char_boundary(text, start.saturating_add(self.max_bytes).min(len));
        if start.saturating_add(self.min_bytes) >= len {
            return len;
        }

        let scan_from = start + self.min_bytes;
        let mut hash: u64 = 0;

        // Prime the window over the last bytes before the scan point so the
        // first candidate boundary sees a full window of history.
        let prime_from = scan_from.saturating_sub(64).max(start);
        for &b in &bytes[prime_from..scan_from] {
            hash = (hash << 1) ^ GEAR[b as usize];
        }

        let mut i = scan_from;
        while i < hard_max {
            hash = (hash << 1) ^ GEAR[bytes[i] as usize];
            i += 1;
            if hash & BOUNDARY_MASK == 0 && text.is_char_boundary(i) {
                return i;
            }
        }

        // No content-defined cut inside the size budget — take the hard max.
        // Trailing remainder shorter than min_bytes is absorbed rather than
        // emitted as a runt chunk.
        if len - hard_max < self.min_bytes {
            len
        } else {
            hard_max
        }
    }

    pub fn estimate_tokens(&self, text: &str) -> usize {
        (text.len() as f64 / self.chars_per_token).ceil() as usize
    }
}

impl Default for Chunker {
    /// ~1–4 KB chunks, averaging ~2 KB — the same working size as the old
    /// 500-token target, so embedding cost per page is unchanged.
    fn default() -> Self {
        Self::new(1024, 4096)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic filler so tests don't depend on prose.
    fn paragraphs(n: usize) -> Vec<String> {
        (0..n)
            .map(|i| {
                format!(
                    "Paragraph {} discusses a distinct topic in enough words to matter. \
                     It repeats the identifier {} several times so the rolling hash sees \
                     genuinely different bytes across paragraphs, and it runs long enough \
                     that a few paragraphs exceed the minimum chunk size on their own.",
                    i, i
                )
            })
            .collect()
    }

    #[test]
    fn test_empty_text() {
        assert!(Chunker::default().chunk("").is_empty());
    }

    #[test]
    fn test_short_text_is_one_chunk() {
        let chunks = Chunker::default().chunk("Short text.");
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].text, "Short text.");
        assert_eq!(chunks[0].index, 0);
    }

    #[test]
    fn test_chunks_are_contiguous_and_ordered() {
        let text = paragraphs(60).join("\n\n");
        let chunks = Chunker::default().chunk(&text);
        assert!(
            chunks.len() > 3,
            "expected several chunks, got {}",
            chunks.len()
        );
        for (i, c) in chunks.iter().enumerate() {
            assert_eq!(c.index, i);
        }
        // No overlap, no gaps: each chunk starts where the last ended.
        for w in chunks.windows(2) {
            assert_eq!(w[0].end_char, w[1].start_char);
        }
        assert_eq!(chunks[0].start_char, 0);
        assert_eq!(chunks.last().unwrap().end_char, text.len());
    }

    #[test]
    fn test_chunks_respect_size_bounds() {
        let text = paragraphs(80).join("\n\n");
        let chunker = Chunker::new(1024, 4096);
        let chunks = chunker.chunk(&text);
        for c in chunks.iter().take(chunks.len() - 1) {
            let len = c.end_char - c.start_char;
            assert!(len >= 1024, "chunk shorter than min: {}", len);
            assert!(len <= 4096, "chunk longer than max: {}", len);
        }
    }

    /// The property the whole incremental-re-embed design rests on.
    #[test]
    fn test_edit_perturbs_only_local_boundaries() {
        let mut ps = paragraphs(60);
        let before = ps.join("\n\n");

        // Edit one paragraph in the middle, keeping its length similar.
        ps[30] = "Paragraph 30 has been rewritten with completely different wording \
                  that nonetheless occupies a comparable amount of space on the page."
            .to_string();
        let after = ps.join("\n\n");

        let chunker = Chunker::default();
        let a = chunker.chunk(&before);
        let b = chunker.chunk(&after);

        let texts_a: Vec<&str> = a.iter().map(|c| c.text.as_str()).collect();
        let texts_b: Vec<&str> = b.iter().map(|c| c.text.as_str()).collect();

        // Count the shared prefix and shared suffix of chunk texts.
        let common_prefix = texts_a
            .iter()
            .zip(texts_b.iter())
            .take_while(|(x, y)| x == y)
            .count();
        let common_suffix = texts_a
            .iter()
            .rev()
            .zip(texts_b.iter().rev())
            .take_while(|(x, y)| x == y)
            .count();

        let changed_a = texts_a.len() - common_prefix - common_suffix;
        let changed_b = texts_b.len() - common_prefix - common_suffix;

        assert!(
            common_prefix > 0,
            "chunks before the edit must be untouched"
        );
        assert!(common_suffix > 0, "chunks after the edit must be untouched");
        assert!(
            changed_a <= 2 && changed_b <= 2,
            "an edit should perturb at most 2 chunks, got {} -> {}",
            changed_a,
            changed_b
        );
    }

    #[test]
    fn test_multibyte_text_never_splits_a_char() {
        // Emoji are 4 bytes each; a naive byte cut panics on slicing.
        let text = "日本語のテキストです。🌱".repeat(600);
        let chunks = Chunker::new(64, 256).chunk(&text);
        assert!(chunks.len() > 1);
        for c in &chunks {
            assert!(text.is_char_boundary(c.start_char));
            assert!(text.is_char_boundary(c.end_char));
        }
    }

    /// The Gear table is baked into every chunk boundary in the corpus, so a
    /// change to it silently invalidates every stored chunk hash. Pin it.
    #[test]
    fn test_gear_table_is_deterministic() {
        // Compile-time construction from a fixed splitmix64 seed: no rand, no
        // build script, no environment input.
        // Golden values, cross-checked against an independent splitmix64
        // implementation rather than copied from this one's output.
        assert_eq!(GEAR[0], 0x6E78_9E6A_A1B9_65F4);
        assert_eq!(GEAR[1], 0x06C4_5D18_8009_454F);
        assert_eq!(GEAR[255], 0xCBDC_6D34_B7C7_534D);
        // Sanity: a degenerate all-zero or all-equal table would defeat the
        // rolling hash entirely.
        assert_ne!(GEAR[0], GEAR[1]);
        assert!(GEAR.iter().all(|&x| x != 0));
    }

    /// `start + max_bytes` must not overflow before the `.min(len)` clamp.
    /// The first call starts at 0 and is safe; the second is not.
    #[test]
    fn test_extreme_bounds_do_not_overflow() {
        let text = paragraphs(200).join("\n\n");
        let chunks = Chunker::new(1, usize::MAX).chunk(&text);
        assert_eq!(chunks.last().unwrap().end_char, text.len());
    }

    /// A document may begin with more whitespace than a whole chunk holds.
    /// There is no previous chunk to absorb it, so coverage from byte 0 has
    /// to be carried forward instead of dropped.
    #[test]
    fn test_leading_whitespace_keeps_coverage_from_zero() {
        let lead: String = " \t\n\r".repeat(1276); // 5104 bytes > max_bytes
        let text = format!("{}real content here", lead);
        let chunks = Chunker::default().chunk(&text);
        assert!(!chunks.is_empty());
        assert_eq!(chunks[0].start_char, 0, "leading whitespace was dropped");
        assert_eq!(chunks.last().unwrap().end_char, text.len());
        assert_eq!(chunks[0].text, "real content here");
    }

    /// The spec'd multi-byte test happens to hit only the `max_bytes` clamp.
    /// Exercise the rolling-hash boundary path on multi-byte text too, since
    /// that is where the char-boundary guard actually lives.
    #[test]
    fn test_multibyte_safe_on_hash_derived_boundaries() {
        let text = "日本語のテキストです。🌱".repeat(4000);
        let chunks = Chunker::default().chunk(&text);
        assert!(chunks.len() > 1);
        for c in &chunks {
            assert!(text.is_char_boundary(c.start_char));
            assert!(text.is_char_boundary(c.end_char));
        }
        // Contiguous and complete.
        for w in chunks.windows(2) {
            assert_eq!(w[0].end_char, w[1].start_char);
        }
        assert_eq!(chunks[0].start_char, 0);
        assert_eq!(chunks.last().unwrap().end_char, text.len());
    }

    #[test]
    fn test_estimate_tokens() {
        let tokens = Chunker::default().estimate_tokens("This is a test");
        assert!(tokens > 0 && tokens < 10);
    }
}
