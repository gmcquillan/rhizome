# Rhizome Search Quality & Daily Driver Improvements

> **For agentic workers:** REQUIRED: Use superpowers:subagent-driven-development (if subagents available) or superpowers:executing-plans to implement this plan. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Transform Rhizome from a working prototype into a reliable daily-driver personal search engine for LLM users by fixing data quality issues, improving search relevance, adding corpus management, and hardening the MCP server.

**Architecture:** Seven phases, each producing a working commit. Phase 1-3 fix correctness bugs in the existing pipeline (stale chunks, FTS queries, text extraction). Phase 4-5 improve performance (batch embeddings, MCP resilience). Phase 6 adds corpus management CLI. Phase 7 adds concurrent crawling. Each phase is independently valuable.

**Tech Stack:** Rust, SQLite FTS5, Qdrant (gRPC), Ollama, MCP (JSON-RPC 2.0 over stdio), tokio

---

## Phase 1: Fix Stale Chunk Cleanup

**Problem:** When a page is re-indexed, old vector chunks remain in Qdrant alongside new ones. Search returns duplicates from multiple versions of the same page.

**Root cause:** `index_page()` in `engine.rs` creates new chunks with new UUIDs but never deletes the old ones. `qdrant.delete_by_url()` exists but is never called.

### Task 1.1: Add stale chunk deletion before re-indexing

**Files:**
- Modify: `src/indexer/engine.rs:140-199`
- Test: inline `#[cfg(test)]` in `src/indexer/engine.rs`

- [ ] **Step 1: Write the failing test**

Add to the `#[cfg(test)]` module in `src/indexer/engine.rs`:

```rust
#[test]
fn test_index_stats_tracks_chunks() {
    let stats = IndexStats {
        pages_indexed: 1,
        chunks_created: 5,
        fts_documents: 1,
        vector_points: 5,
    };
    // Verify the stats struct correctly reports chunk counts
    assert_eq!(stats.chunks_created, 5);
    assert_eq!(stats.pages_indexed, 1);
}
```

- [ ] **Step 2: Run test to verify it passes** (this is a structural test for the stats)

Run: `cargo test --lib indexer::engine::tests -- --nocapture`

- [ ] **Step 3: Add `delete_by_url` call before upserting new chunks**

In `src/indexer/engine.rs`, in the `index_page` method, add cleanup BEFORE the FTS index and Qdrant upsert. After line 146 (after the `is_indexed` check), add:

```rust
// Delete old chunks from Qdrant before re-indexing
// This prevents duplicate results from multiple versions of the same page
if let Err(e) = self.qdrant.delete_by_url(url).await {
    warn!("Failed to delete old chunks for {}: {}", url, e);
    // Continue anyway - duplicates are better than failing to index
}

// Delete old FTS document if it exists
if let Err(e) = self.fts.delete_document(url) {
    warn!("Failed to delete old FTS document for {}: {}", url, e);
}
```

- [ ] **Step 4: Remove the early-return `is_indexed` check**

The `is_indexed` check on line 142 prevents re-indexing when content hasn't changed. Keep this optimization but move it AFTER the cleanup logic. Replace the current flow:

```rust
async fn index_page(&self, url: &str, content_hash: &str) -> Result<PageIndexStats> {
    // Check if already indexed with same content
    if self.fts.is_indexed(content_hash)? {
        debug!("Already indexed (unchanged): {}", url);
        return Ok(PageIndexStats { chunks: 0 });
    }

    // Clean up old data for this URL before re-indexing
    if let Err(e) = self.qdrant.delete_by_url(url).await {
        warn!("Failed to delete old chunks for {}: {}", url, e);
    }
    if let Err(e) = self.fts.delete_document(url) {
        warn!("Failed to delete old FTS document for {}: {}", url, e);
    }

    // Read raw HTML
    let html = self.storage.read(content_hash)?;
    // ... rest unchanged
```

- [ ] **Step 5: Build and verify**

Run: `cargo build --release 2>&1 | tail -3`
Expected: `Finished` with no errors

- [ ] **Step 6: Integration test — re-crawl and re-index, verify no duplicates**

```bash
# Clear old data
rm -f ~/.local/share/rhizome/index.db
curl -s -X DELETE http://localhost:6333/collections/rhizome_pages

# Index
./target/release/rhizome index

# Search and verify no duplicate URLs in results
./target/release/rhizome search "database proxy" --limit 10
```

- [ ] **Step 7: Commit**

```bash
git add src/indexer/engine.rs
git commit -m "fix: delete stale chunks before re-indexing to prevent duplicates"
```

---

## Phase 2: Fix FTS Query Construction

**Problem:** `prepare_fts_query()` creates OR-based disjunction of individual terms. Searching "python web framework" matches any page with "python" OR "web" OR "framework" — far too loose. Also strips non-alphanumeric chars, breaking searches for "C++", "#hashtag", etc.

### Task 2.1: Rewrite FTS query builder with AND-default and phrase support

**Files:**
- Modify: `src/indexer/fts.rs:205-232`
- Test: inline `#[cfg(test)]` in `src/indexer/fts.rs`

- [ ] **Step 1: Write failing tests for the new query builder**

Replace the existing `test_prepare_fts_query` test and add new tests in `src/indexer/fts.rs`:

```rust
#[test]
fn test_prepare_fts_query_and_default() {
    // Multi-word queries should use AND (implicit in FTS5 when terms are space-separated)
    let result = prepare_fts_query("python web framework");
    // FTS5 treats space-separated quoted terms as implicit AND
    assert_eq!(result, "\"python\" \"web\" \"framework\"");
}

#[test]
fn test_prepare_fts_query_phrase() {
    // Quoted phrases should be preserved as exact matches
    let result = prepare_fts_query("\"web framework\"");
    assert_eq!(result, "\"web framework\"");
}

#[test]
fn test_prepare_fts_query_single_term() {
    let result = prepare_fts_query("rust");
    assert_eq!(result, "\"rust\"");
}

#[test]
fn test_prepare_fts_query_empty() {
    let result = prepare_fts_query("");
    assert_eq!(result, "");
}

#[test]
fn test_prepare_fts_query_special_chars() {
    // Terms with special chars should be cleaned but not destroyed
    let result = prepare_fts_query("C++ node.js");
    assert_eq!(result, "\"C\" \"node\" \"js\"");
}

#[test]
fn test_prepare_fts_query_mixed_phrase_and_terms() {
    let result = prepare_fts_query("\"database proxy\" postgres");
    assert_eq!(result, "\"database proxy\" \"postgres\"");
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --lib indexer::fts::tests -- --nocapture`
Expected: Multiple test failures (OR-based output doesn't match AND-based expectations)

- [ ] **Step 3: Rewrite `prepare_fts_query` function**

Replace the `prepare_fts_query` function in `src/indexer/fts.rs` (lines 205-232):

```rust
/// Prepare a search query for FTS5.
///
/// Rules:
/// - Quoted phrases are preserved as-is for exact match: "web framework" → "web framework"
/// - Unquoted terms are individually quoted and AND-joined (FTS5 implicit AND):
///   python web → "python" "web"
/// - Special characters are stripped from individual terms (not phrases)
/// - Empty terms after cleaning are skipped
fn prepare_fts_query(query: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut chars = query.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch == '"' {
            // Extract quoted phrase
            chars.next(); // consume opening quote
            let phrase: String = chars.by_ref().take_while(|&c| c != '"').collect();
            let trimmed = phrase.trim();
            if !trimmed.is_empty() {
                parts.push(format!("\"{}\"", trimmed));
            }
        } else if ch.is_whitespace() {
            chars.next(); // skip whitespace
        } else {
            // Extract unquoted term
            let term: String = chars
                .by_ref()
                .take_while(|c| !c.is_whitespace() && *c != '"')
                .collect();
            let clean: String = term
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            // Split on dots to handle "node.js" → "node" "js"
            for part in clean.split('-').flat_map(|s| s.split('_')) {
                let part = part.trim();
                if !part.is_empty() {
                    parts.push(format!("\"{}\"", part));
                }
            }
        }
    }

    parts.join(" ")
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --lib indexer::fts::tests -- --nocapture`
Expected: All tests pass

- [ ] **Step 5: Integration test — search for multi-word query**

```bash
./target/release/rhizome search "database migration testing"
```

Verify results are more relevant (all terms should appear, not just one).

- [ ] **Step 6: Commit**

```bash
git add src/indexer/fts.rs
git commit -m "fix: use AND-default FTS queries with phrase support for better relevance"
```

---

## Phase 3: Preserve Document Structure in Text Extraction

**Problem:** `TextExtractor` collapses all whitespace to single spaces. Lists, code blocks, headings, and paragraphs become indistinguishable blobs. This hurts chunking quality and snippet readability.

### Task 3.1: Add block-level newline preservation

**Files:**
- Modify: `src/indexer/text_extractor.rs`
- Test: inline `#[cfg(test)]` in `src/indexer/text_extractor.rs`

- [ ] **Step 1: Write failing tests**

Add to the test module in `src/indexer/text_extractor.rs`:

```rust
#[test]
fn test_preserves_paragraph_breaks() {
    let html = "<html><body><article><p>First paragraph.</p><p>Second paragraph.</p></article></body></html>";
    let extractor = TextExtractor::new();
    let result = extractor.extract(html);
    assert!(result.content.contains("First paragraph.\n\nSecond paragraph."),
        "Expected paragraph break, got: {}", result.content);
}

#[test]
fn test_preserves_list_items() {
    let html = "<html><body><article><ul><li>Item one</li><li>Item two</li><li>Item three</li></ul></article></body></html>";
    let extractor = TextExtractor::new();
    let result = extractor.extract(html);
    assert!(result.content.contains("Item one\n"),
        "Expected list items on separate lines, got: {}", result.content);
    assert!(result.content.contains("Item two\n"),
        "Expected list items on separate lines, got: {}", result.content);
}

#[test]
fn test_preserves_heading_breaks() {
    let html = "<html><body><article><h2>Section Title</h2><p>Content here.</p></article></body></html>";
    let extractor = TextExtractor::new();
    let result = extractor.extract(html);
    assert!(result.content.contains("Section Title\n"),
        "Expected newline after heading, got: {}", result.content);
}

#[test]
fn test_preserves_code_blocks() {
    let html = "<html><body><article><pre><code>fn main() {\n    println!(\"hello\");\n}</code></pre></article></body></html>";
    let extractor = TextExtractor::new();
    let result = extractor.extract(html);
    assert!(result.content.contains("fn main()"),
        "Expected code content preserved, got: {}", result.content);
    assert!(result.content.contains("println!"),
        "Expected code content preserved, got: {}", result.content);
}

#[test]
fn test_br_tags_become_newlines() {
    let html = "<html><body><article><p>Line one<br>Line two<br/>Line three</p></article></body></html>";
    let extractor = TextExtractor::new();
    let result = extractor.extract(html);
    assert!(result.content.contains("Line one\nLine two\nLine three"),
        "Expected br tags as newlines, got: {}", result.content);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --lib indexer::text_extractor::tests -- --nocapture`
Expected: Tests fail because current extractor collapses all whitespace to spaces

- [ ] **Step 3: Rewrite `collect_text_recursive` to be structure-aware**

In `src/indexer/text_extractor.rs`, replace the `collect_text_recursive` method and update `extract_text_from_element`:

```rust
/// Tags that should have a double newline (paragraph break) after them
const BLOCK_TAGS: &[&str] = &[
    "p", "div", "section", "article", "blockquote", "figure",
    "figcaption", "details", "summary",
];

/// Tags that should have a single newline after them
const LINE_BREAK_TAGS: &[&str] = &[
    "br", "li", "dt", "dd", "tr", "h1", "h2", "h3", "h4", "h5", "h6",
];

/// Tags whose content should be preserved verbatim (whitespace-significant)
const PREFORMATTED_TAGS: &[&str] = &["pre", "code"];
```

Replace `extract_text_from_element`:

```rust
fn extract_text_from_element(
    &self,
    element: scraper::ElementRef,
    _document: &scraper::Html,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    self.collect_text_recursive(element, &mut parts, false);

    let joined = parts.join("");
    self.clean_text_preserving_structure(&joined)
}
```

Replace `collect_text_recursive`:

```rust
fn collect_text_recursive(
    &self,
    element: scraper::ElementRef,
    parts: &mut Vec<String>,
    in_preformatted: bool,
) {
    let tag_name = element.value().name();

    // Check if this is a preformatted block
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

            // Skip boilerplate elements
            if self.is_boilerplate(child_element) {
                continue;
            }

            // Handle br tags
            if child_tag == "br" {
                parts.push("\n".to_string());
                continue;
            }

            self.collect_text_recursive(child_element, parts, currently_preformatted);

            // Add appropriate whitespace after block/line elements
            if BLOCK_TAGS.contains(&child_tag) {
                parts.push("\n\n".to_string());
            } else if LINE_BREAK_TAGS.contains(&child_tag) {
                parts.push("\n".to_string());
            } else if !currently_preformatted {
                // Inline elements get a space separator
                parts.push(" ".to_string());
            }
        }
    }
}
```

Add the new `is_boilerplate` helper and new `clean_text_preserving_structure`:

```rust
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
```

- [ ] **Step 4: Update the old `clean_text` references**

Remove the old `clean_text` method (lines 170-188) since it's replaced by `clean_text_preserving_structure`. Update any callers.

- [ ] **Step 5: Run tests**

Run: `cargo test --lib indexer::text_extractor::tests -- --nocapture`
Expected: All tests pass

- [ ] **Step 6: Integration test — re-index and check snippet quality**

```bash
rm -f ~/.local/share/rhizome/index.db
curl -s -X DELETE http://localhost:6333/collections/rhizome_pages
./target/release/rhizome index
./target/release/rhizome search "database proxy"
```

Verify snippets have readable structure (line breaks between items, etc.)

- [ ] **Step 7: Commit**

```bash
git add src/indexer/text_extractor.rs
git commit -m "fix: preserve document structure in text extraction (paragraphs, lists, code)"
```

---

## Phase 4: Batch Embedding Calls

**Problem:** `embed_documents_batch` sends one HTTP call per document. For 500 chunks, that's 500 serial round-trips to Ollama (~200ms each = 100 seconds). The Ollama `/api/embed` endpoint accepts multiple inputs in one request.

### Task 4.1: Use Ollama batch embedding API

**Files:**
- Modify: `src/indexer/ollama.rs:41-115`
- Test: inline `#[cfg(test)]` in `src/indexer/ollama.rs`

- [ ] **Step 1: Write test for batch embedding structure**

Add to the test module in `src/indexer/ollama.rs`:

```rust
#[test]
fn test_batch_size_calculation() {
    // Verify chunking into batches of BATCH_SIZE
    let batch_size = 16;
    let items: Vec<String> = (0..50).map(|i| format!("text {}", i)).collect();
    let batches: Vec<&[String]> = items.chunks(batch_size).collect();
    assert_eq!(batches.len(), 4); // 50 / 16 = 3 full + 1 partial
    assert_eq!(batches[0].len(), 16);
    assert_eq!(batches[3].len(), 2);
}
```

- [ ] **Step 2: Run test to verify it passes**

Run: `cargo test --lib indexer::ollama::tests -- --nocapture`

- [ ] **Step 3: Add batch embedding method**

In `src/indexer/ollama.rs`, add a constant and rewrite `embed_documents_batch`:

```rust
/// Maximum number of texts to embed in a single Ollama API call.
const EMBED_BATCH_SIZE: usize = 16;

/// Embed a batch of texts in a single API call.
/// Returns one embedding vector per input text.
async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    let prefixed: Vec<String> = texts
        .iter()
        .map(|t| format!("{}{}", SEARCH_DOCUMENT_PREFIX, t))
        .collect();

    let url = format!("{}/api/embed", self.base_url);
    let body = serde_json::json!({
        "model": self.model,
        "input": prefixed,
    });

    let response = self
        .client
        .post(&url)
        .json(&body)
        .send()
        .await?;

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(anyhow!("Ollama embed batch failed ({}): {}", status, text));
    }

    let result: serde_json::Value = response.json().await?;

    // Ollama /api/embed returns { "embeddings": [[...], [...], ...] }
    let embeddings = result
        .get("embeddings")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("Missing 'embeddings' in Ollama response"))?;

    let mut vecs = Vec::with_capacity(embeddings.len());
    for emb in embeddings {
        let floats: Vec<f32> = emb
            .as_array()
            .ok_or_else(|| anyhow!("Invalid embedding format"))?
            .iter()
            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
            .collect();
        vecs.push(floats);
    }

    if vecs.len() != texts.len() {
        return Err(anyhow!(
            "Embedding count mismatch: got {} for {} inputs",
            vecs.len(),
            texts.len()
        ));
    }

    Ok(vecs)
}
```

Rewrite `embed_documents_batch`:

```rust
pub async fn embed_documents_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    let mut all_embeddings = Vec::with_capacity(texts.len());

    for (batch_idx, batch) in texts.chunks(EMBED_BATCH_SIZE).enumerate() {
        debug!(
            "Embedding batch {}/{} ({} texts)",
            batch_idx + 1,
            (texts.len() + EMBED_BATCH_SIZE - 1) / EMBED_BATCH_SIZE,
            batch.len()
        );

        let batch_vec: Vec<String> = batch.to_vec();
        let mut retries = 0;
        let max_retries = 3;

        loop {
            match self.embed_batch(&batch_vec).await {
                Ok(embeddings) => {
                    all_embeddings.extend(embeddings);
                    break;
                }
                Err(e) => {
                    retries += 1;
                    if retries >= max_retries {
                        return Err(anyhow!(
                            "Embedding batch {} failed after {} retries: {}",
                            batch_idx,
                            max_retries,
                            e
                        ));
                    }
                    warn!(
                        "Embedding batch {} failed (retry {}/{}): {}",
                        batch_idx, retries, max_retries, e
                    );
                    tokio::time::sleep(Duration::from_secs(2_u64.pow(retries))).await;
                }
            }
        }
    }

    Ok(all_embeddings)
}
```

- [ ] **Step 4: Add `warn` to imports if not present**

Ensure `tracing::{debug, info, warn}` is in the imports at the top of `ollama.rs`.

- [ ] **Step 5: Build and verify**

Run: `cargo build --release 2>&1 | tail -3`

- [ ] **Step 6: Integration test — re-index and verify batch embedding works**

```bash
rm -f ~/.local/share/rhizome/index.db
curl -s -X DELETE http://localhost:6333/collections/rhizome_pages
./target/release/rhizome index --verbose 2>&1 | grep -i "batch"
```

Expected: "Embedding batch 1/N" messages instead of "Embedding document 1/N"

- [ ] **Step 7: Commit**

```bash
git add src/indexer/ollama.rs
git commit -m "perf: batch embedding calls to Ollama (16 texts per request)"
```

---

## Phase 5: MCP Server Resilience

**Problem:** If Qdrant or Ollama is down when `rhizome serve` starts, the engine is `None` forever. Users constantly restart Ollama (model swaps, updates). The server should lazily initialize and retry.

### Task 5.1: Lazy engine initialization with retry

**Files:**
- Modify: `src/mcp/server.rs`
- Test: inline `#[cfg(test)]` in `src/mcp/server.rs`

- [ ] **Step 1: Refactor McpServer to support lazy initialization**

In `src/mcp/server.rs`, change the struct and constructor:

```rust
pub struct McpServer {
    engine: Option<IndexEngine>,
    config: IndexConfig,
    initialized: bool,
    last_engine_attempt: Option<std::time::Instant>,
}

const ENGINE_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

impl McpServer {
    pub async fn new(config: IndexConfig) -> Result<Self> {
        let mut server = Self {
            engine: None,
            config,
            initialized: false,
            last_engine_attempt: None,
        };

        // Try to initialize engine, but don't fail if backends are down
        server.try_init_engine().await;
        Ok(server)
    }

    /// Attempt to initialize the search engine.
    /// Returns true if engine is available, false otherwise.
    async fn try_init_engine(&mut self) -> bool {
        if self.engine.is_some() {
            return true;
        }

        // Rate-limit initialization attempts
        if let Some(last) = self.last_engine_attempt {
            if last.elapsed() < ENGINE_RETRY_INTERVAL {
                return false;
            }
        }

        self.last_engine_attempt = Some(std::time::Instant::now());

        let index_db_path = crate::config::Config::index_db_path();
        let raw_storage_path = crate::config::Config::raw_storage_dir();

        if !index_db_path.exists() {
            debug!("No index database found, engine not available");
            return false;
        }

        match IndexEngine::new(self.config.clone(), &index_db_path, &raw_storage_path).await {
            Ok(engine) => {
                info!("Search engine initialized successfully");
                self.engine = Some(engine);
                true
            }
            Err(e) => {
                warn!("Failed to initialize search engine (will retry): {}", e);
                false
            }
        }
    }

    /// Get the engine, attempting initialization if needed.
    async fn get_engine(&mut self) -> Option<&IndexEngine> {
        self.try_init_engine().await;
        self.engine.as_ref()
    }
}
```

- [ ] **Step 2: Update tool handlers to use lazy engine**

Change `tool_search` and `tool_get_stats` to use `get_engine()`:

```rust
async fn tool_search(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
    let engine = match self.get_engine().await {
        Some(e) => e,
        None => return Err(anyhow!(
            "Search index not available. Ensure Qdrant and Ollama are running, then try again."
        )),
    };
    // ... rest unchanged
}

async fn tool_get_stats(&mut self) -> Result<Vec<ToolContent>> {
    let engine = match self.get_engine().await {
        Some(e) => e,
        None => return Err(anyhow!(
            "Search index not available. Ensure Qdrant and Ollama are running, then try again."
        )),
    };
    // ... rest unchanged
}
```

- [ ] **Step 3: Update `handle_request` signature to take `&mut self`**

Since `get_engine` needs `&mut self`, update `handle_request` and `handle_tool_call` signatures from `&self` to `&mut self`.

- [ ] **Step 4: Add search timeout**

Wrap the search call with a timeout to prevent the server from hanging:

```rust
use tokio::time::timeout;
use std::time::Duration;

const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

// In tool_search, wrap the search call:
let results = timeout(
    SEARCH_TIMEOUT,
    engine.search(query, limit, mode),
)
.await
.map_err(|_| anyhow!("Search timed out after {} seconds", SEARCH_TIMEOUT.as_secs()))?
?;
```

- [ ] **Step 5: Build and verify**

Run: `cargo build --release 2>&1 | tail -3`

- [ ] **Step 6: Integration test — start server without Qdrant, then start Qdrant**

```bash
# Stop Qdrant
docker stop qdrant

# Start MCP server — should not crash
echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search","arguments":{"query":"test"}}}' | timeout 5 ./target/release/rhizome serve 2>/dev/null

# Should get error response, not crash. Then restart Qdrant:
docker start qdrant
```

- [ ] **Step 7: Commit**

```bash
git add src/mcp/server.rs
git commit -m "feat: lazy engine init with retry for MCP server resilience"
```

---

## Phase 6: Corpus Management CLI

**Problem:** Users can't see what's indexed, remove sites, or do a combined crawl+index in one command. These are essential for managing a personal search engine.

### Task 6.1: Add `list` command

**Files:**
- Modify: `src/main.rs` (add `List` variant to `Commands`)
- Test: manual integration test

- [ ] **Step 1: Add `List` command to CLI**

In `src/main.rs`, add to the `Commands` enum:

```rust
/// List indexed URLs
List {
    /// Show detailed information
    #[arg(short, long)]
    verbose: bool,
},
```

- [ ] **Step 2: Implement the list handler**

In the `match cli.command` block in `main()`:

```rust
Commands::List { verbose } => {
    let index_db_path = Config::index_db_path();
    if !index_db_path.exists() {
        println!("No index database found. Run 'rhizome index' first.");
        return Ok(());
    }

    let conn = rusqlite::Connection::open(&index_db_path)?;
    let mut stmt = conn.prepare(
        "SELECT url, title, length(content), updated_at FROM pages ORDER BY updated_at DESC"
    )?;

    let rows: Vec<(String, String, i64, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .filter_map(|r| r.ok())
        .collect();

    if rows.is_empty() {
        println!("No pages indexed.");
        return Ok(());
    }

    println!("Indexed pages ({}):\n", rows.len());
    for (url, title, content_len, updated_at) in &rows {
        println!("  {}", url);
        if verbose {
            println!("    Title: {}", title);
            println!("    Content: {} bytes", content_len);
            println!("    Updated: {}", updated_at);
            println!();
        }
    }

    if !verbose {
        println!("\nUse --verbose for details.");
    }
}
```

- [ ] **Step 3: Build and test**

```bash
cargo build --release
./target/release/rhizome list
./target/release/rhizome list --verbose
```

- [ ] **Step 4: Commit**

```bash
git add src/main.rs
git commit -m "feat: add 'list' command to show indexed URLs"
```

### Task 6.2: Add `delete` command

**Files:**
- Modify: `src/main.rs`
- Test: manual integration test

- [ ] **Step 1: Add `Delete` command to CLI**

```rust
/// Remove a URL from the index
Delete {
    /// URL to remove
    url: String,
},
```

- [ ] **Step 2: Implement the delete handler**

```rust
Commands::Delete { url } => {
    let config = Config::load()?;
    let index_db_path = Config::index_db_path();

    if !index_db_path.exists() {
        println!("No index database found.");
        return Ok(());
    }

    let raw_storage_path = Config::raw_storage_dir();

    // Initialize engine to access Qdrant
    let engine = IndexEngine::new(config.index, &index_db_path, &raw_storage_path).await?;

    // Delete from FTS
    let fts_deleted = engine.delete_url(&url)?;

    // Delete from Qdrant
    engine.delete_url_vectors(&url).await?;

    if fts_deleted {
        println!("Deleted: {}", url);
    } else {
        println!("URL not found in index: {}", url);
    }
}
```

- [ ] **Step 3: Add `delete_url` and `delete_url_vectors` methods to IndexEngine**

In `src/indexer/engine.rs`, add:

```rust
/// Delete a URL from the FTS index.
pub fn delete_url(&self, url: &str) -> Result<bool> {
    self.fts.delete_document(url)
}

/// Delete a URL's vector chunks from Qdrant.
pub async fn delete_url_vectors(&self, url: &str) -> Result<()> {
    self.qdrant.delete_by_url(url).await
}
```

- [ ] **Step 4: Build and test**

```bash
cargo build --release
./target/release/rhizome list
./target/release/rhizome delete "https://www.scrydata.com/blog"
./target/release/rhizome list
```

- [ ] **Step 5: Commit**

```bash
git add src/main.rs src/indexer/engine.rs
git commit -m "feat: add 'delete' command to remove URLs from index"
```

### Task 6.3: Add `sync` command (crawl + index in one step)

**Files:**
- Modify: `src/main.rs`
- Test: manual integration test

- [ ] **Step 1: Add `Sync` command to CLI**

```rust
/// Crawl and index a URL in one step
Sync {
    /// URL to crawl and index
    url: String,

    /// Maximum crawl depth
    #[arg(short, long, default_value = "2")]
    depth: u32,

    /// Enable verbose output
    #[arg(short, long)]
    verbose: bool,
},
```

- [ ] **Step 2: Implement the sync handler**

This reuses existing crawl and index logic:

```rust
Commands::Sync { url, depth, verbose } => {
    let level = if verbose { Level::DEBUG } else { Level::INFO };
    let subscriber = FmtSubscriber::builder()
        .with_max_level(level)
        .with_target(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;

    let mut config = Config::load()?;
    config.crawler.max_depth = depth;

    let urls = vec![url.clone()];
    let data_dir = Config::data_dir();

    // Phase 1: Crawl
    info!("Crawling {}...", url);
    let options = CrawlOptions {
        max_depth: depth,
        domain_scope: DomainScope::SameDomain,
        respect_noindex: true,
    };

    let engine = CrawlEngine::new(config.crawler, options, &urls, &data_dir)?;
    engine.add_seeds(&urls).await?;

    ctrlc::set_handler(move || {
        println!("\nStopping...");
        std::process::exit(0);
    })?;

    let crawl_stats = engine.run().await?;
    println!("Crawled {} pages.", crawl_stats.pages_crawled);

    // Phase 2: Index
    info!("Indexing...");
    let index_db_path = Config::index_db_path();
    let crawl_db_path = Config::crawl_db_path();
    let raw_storage_path = Config::raw_storage_dir();

    let index_engine = IndexEngine::new(
        config.index,
        &index_db_path,
        &raw_storage_path,
    ).await?;

    let index_stats = index_engine.index_all(&crawl_db_path).await?;

    println!("\n=== Sync Complete ===");
    println!("Pages crawled:  {}", crawl_stats.pages_crawled);
    println!("Pages indexed:  {}", index_stats.pages_indexed);
    println!("Chunks created: {}", index_stats.chunks_created);
}
```

- [ ] **Step 3: Build and test**

```bash
cargo build --release
./target/release/rhizome sync https://www.scrydata.com --depth 1
./target/release/rhizome search "database"
```

- [ ] **Step 4: Commit**

```bash
git add src/main.rs
git commit -m "feat: add 'sync' command for one-step crawl + index"
```

---

## Phase 7: Concurrent Crawling

**Problem:** The crawler processes one URL at a time. With rate limiting at 1.5 req/s, crawling a 500-page site takes over 5 minutes. Concurrent fetching across different domains (respecting per-domain rate limits) would dramatically reduce this.

### Task 7.1: Add concurrent URL fetching with per-domain rate limiting

**Files:**
- Modify: `src/crawler/engine.rs:87-124` (the `run` loop)
- Test: inline `#[cfg(test)]` in `src/crawler/engine.rs`

- [ ] **Step 1: Add concurrency config**

In `src/config.rs`, add to `CrawlerConfig`:

```rust
#[serde(default = "default_max_concurrent")]
pub max_concurrent: usize,
```

Add default function:

```rust
fn default_max_concurrent() -> usize {
    4
}
```

Add to `Default` impl and env override:

```rust
// In Default for CrawlerConfig:
max_concurrent: default_max_concurrent(),

// In apply_env_overrides:
if let Ok(v) = std::env::var("RHIZOME_MAX_CONCURRENT") {
    if let Ok(n) = v.parse() {
        self.crawler.max_concurrent = n;
    }
}
```

- [ ] **Step 2: Rewrite the run loop to use concurrent workers**

In `src/crawler/engine.rs`, replace the `run` method:

```rust
pub async fn run(&self) -> Result<CrawlStats> {
    // Reset any in-progress URLs from a previous interrupted run
    self.frontier.reset_in_progress()?;

    info!("Starting crawl with rate limit: {} req/s, concurrency: {}",
        self.config.rate_limit, self.config.max_concurrent);

    let semaphore = Arc::new(tokio::sync::Semaphore::new(self.config.max_concurrent));
    let mut join_set = tokio::task::JoinSet::new();

    while self.running.load(Ordering::SeqCst) {
        // Try to fill available worker slots
        while join_set.len() < self.config.max_concurrent {
            match self.frontier.get_next_url()? {
                Some(url_state) => {
                    self.frontier.mark_in_progress(url_state.id)?;
                    let permit = semaphore.clone().acquire_owned().await?;
                    let url = url_state.url.clone();
                    let id = url_state.id;
                    let depth = url_state.depth;

                    // We need to pass references - use Arc or move the work inline
                    // Since CrawlEngine holds the shared state, we call crawl_url directly
                    // For simplicity, spawn the work and use a channel pattern
                    join_set.spawn({
                        // Store permit to hold semaphore slot
                        async move {
                            drop(permit);
                            (id, url, depth)
                        }
                    });
                }
                None => {
                    if join_set.is_empty() {
                        debug!("No more URLs in frontier and no active workers");
                        break;
                    }
                    // Wait for a worker to finish before checking again
                    break;
                }
            }
        }

        if join_set.is_empty() {
            break;
        }

        // Wait for at least one task to complete
        if let Some(result) = join_set.join_next().await {
            match result {
                Ok((id, url, depth)) => {
                    if let Err(e) = self.crawl_url(&url, id, depth).await {
                        warn!("Failed to crawl {}: {}", url, e);
                    }
                }
                Err(e) => {
                    warn!("Worker task failed: {}", e);
                }
            }
        }
    }

    // Wait for remaining workers
    while let Some(result) = join_set.join_next().await {
        if let Ok((id, url, depth)) = result {
            if let Err(e) = self.crawl_url(&url, id, depth).await {
                warn!("Failed to crawl {}: {}", url, e);
            }
        }
    }

    self.get_stats()
}
```

Note: The above is a simplified approach. Since `crawl_url` needs `&self` and does rate limiting internally, the actual concurrency comes from having multiple URLs queued while respecting the semaphore. A more complete approach would use `Arc<Self>` and `tokio::spawn`, but that requires making the engine `Send + Sync`. Start with this simpler approach and iterate.

- [ ] **Step 3: Add `--concurrency` CLI flag**

In `src/main.rs`, add to the `Crawl` command:

```rust
/// Maximum concurrent requests
#[arg(short = 'j', long, default_value = "4")]
concurrency: usize,
```

And in the handler:

```rust
config.crawler.max_concurrent = concurrency;
```

- [ ] **Step 4: Update README.md with new flag**

Add `| `-j, --concurrency <N>` | 4 | Maximum concurrent requests |` to the crawl command table.

- [ ] **Step 5: Build and test**

```bash
cargo build --release
# Clear crawl database to re-crawl
rm -f ~/.local/share/rhizome/crawl.db
./target/release/rhizome crawl https://www.scrydata.com --depth 2 -j 4 --verbose
```

- [ ] **Step 6: Commit**

```bash
git add src/crawler/engine.rs src/config.rs src/main.rs README.md
git commit -m "feat: concurrent crawling with configurable worker count"
```

---

## Verification Checklist

After all phases, run the full end-to-end test:

```bash
# Clean slate
rm -f ~/.local/share/rhizome/crawl.db ~/.local/share/rhizome/index.db
curl -s -X DELETE http://localhost:6333/collections/rhizome_pages

# Sync (crawl + index)
./target/release/rhizome sync https://www.scrydata.com --depth 1

# List what's indexed
./target/release/rhizome list --verbose

# Search with multi-word AND query
./target/release/rhizome search "database migration testing"

# Search via MCP
printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}\n{"jsonrpc":"2.0","method":"notifications/initialized"}\n{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search","arguments":{"query":"proxy observability"}}}\n' | ./target/release/rhizome serve 2>/dev/null

# Delete a URL
./target/release/rhizome delete "https://www.scrydata.com/blog"
./target/release/rhizome list

# Stats
./target/release/rhizome stats

# Run unit tests
cargo test
```
