# Graph Memory Layers Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add three graph layers (link, entity, similarity) to Rhizome's SQLite index, enhancing search ranking via RRF fusion and enabling new graph traversal queries via MCP and HTTP.

**Architecture:** Three new table families in `index.db` (migration v4), a graph module for storage/queries/PageRank, an entity extractor for heuristic+LLM NER, and similarity graph construction from existing embeddings. Graph signals feed into the existing RRF fusion as a third rank source.

**Tech Stack:** Rust, SQLite (rusqlite), sqlite-vec, scraper (HTML parsing), Ollama (LLM entity extraction), serde/serde_json (API types)

**Spec:** `docs/superpowers/specs/2026-03-27-graph-memory-layers-design.md`

---

## File Structure

**New files:**
- `src/indexer/graph.rs` — Graph storage (link edges, similarity edges), PageRank, traversal queries, similarity batch construction, reinforcement logic
- `src/indexer/entity_extractor.rs` — Heuristic + LLM entity extraction, canonicalization, entity storage/queries

**Modified files:**
- `src/indexer/fts.rs` — Schema migration v3→v4 (graph tables, `graph_authority` column)
- `src/indexer/mod.rs` — Register new modules and re-exports
- `src/indexer/engine.rs` — Populate link_edges and page_entities during indexing, similarity batch build
- `src/indexer/search.rs` — Graph score computation, third RRF rank source
- `src/crawler/link_extractor.rs` — New `extract_links_with_anchors()` returning `(url, anchor_text)` pairs
- `src/config.rs` — `GraphConfig` struct under `IndexConfig`
- `src/mcp/server.rs` — Three new MCP tools
- `src/indexer/export.rs` — Include graph tables in export schema and copy
- `src/indexer/import.rs` — Validate and handle graph tables in remote indexes

---

## Task 1: Schema Migration v4

**Files:**
- Modify: `src/indexer/fts.rs:63-106` (init_schema method)

- [ ] **Step 1: Write test for v4 migration**

Add to `src/indexer/fts.rs` in the `#[cfg(test)] mod tests` block:

```rust
#[test]
fn test_migrate_to_v4_creates_graph_tables() {
    let conn = Connection::open_in_memory().unwrap();
    let index = FtsIndex::new(conn).unwrap();

    // Verify link_edges table exists
    let count: i64 = index.conn().query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='link_edges'",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1, "link_edges table should exist");

    // Verify entities table exists
    let count: i64 = index.conn().query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='entities'",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1, "entities table should exist");

    // Verify page_entities table exists
    let count: i64 = index.conn().query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='page_entities'",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1, "page_entities table should exist");

    // Verify similarity_edges table exists
    let count: i64 = index.conn().query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='similarity_edges'",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1, "similarity_edges table should exist");

    // Verify graph_authority column on pages
    let count: i64 = index.conn().query_row(
        "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name='graph_authority'",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1, "pages.graph_authority column should exist");

    // Verify schema_version is 4
    let version: i64 = index.conn().query_row(
        "SELECT MAX(version) FROM schema_version",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(version, 4);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib indexer::fts::tests::test_migrate_to_v4_creates_graph_tables`
Expected: FAIL — tables don't exist yet, version is 3.

- [ ] **Step 3: Implement v4 migration**

In `src/indexer/fts.rs`, add the migration method and wire it into `init_schema`:

Add after `migrate_v2_to_v3`:

```rust
fn migrate_v3_to_v4(&self) -> Result<()> {
    self.conn.execute_batch(
        r#"
        -- Link graph
        CREATE TABLE IF NOT EXISTS link_edges (
            source_page_id TEXT NOT NULL,
            target_url TEXT NOT NULL,
            anchor_text TEXT,
            UNIQUE(source_page_id, target_url)
        );
        CREATE INDEX IF NOT EXISTS idx_link_target ON link_edges(target_url);
        CREATE INDEX IF NOT EXISTS idx_link_source ON link_edges(source_page_id);

        -- Entity graph
        CREATE TABLE IF NOT EXISTS entities (
            entity_id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            entity_type TEXT NOT NULL,
            canonical_name TEXT NOT NULL,
            UNIQUE(canonical_name, entity_type)
        );

        CREATE TABLE IF NOT EXISTS page_entities (
            page_id TEXT NOT NULL,
            entity_id INTEGER NOT NULL REFERENCES entities(entity_id),
            mention_count INTEGER DEFAULT 1,
            source TEXT NOT NULL,
            confidence REAL DEFAULT 1.0,
            PRIMARY KEY (page_id, entity_id)
        );
        CREATE INDEX IF NOT EXISTS idx_entity_pages ON page_entities(entity_id);

        -- Similarity graph
        CREATE TABLE IF NOT EXISTS similarity_edges (
            chunk_a INTEGER NOT NULL,
            chunk_b INTEGER NOT NULL,
            base_score REAL NOT NULL,
            interaction_boost REAL DEFAULT 0.0,
            combined_score REAL GENERATED ALWAYS AS (base_score + interaction_boost) STORED,
            created_at TEXT DEFAULT (datetime('now')),
            last_reinforced TEXT,
            PRIMARY KEY (chunk_a, chunk_b),
            CHECK (chunk_a < chunk_b)
        );
        CREATE INDEX IF NOT EXISTS idx_sim_chunk_a ON similarity_edges(chunk_a);
        CREATE INDEX IF NOT EXISTS idx_sim_chunk_b ON similarity_edges(chunk_b);
        CREATE INDEX IF NOT EXISTS idx_sim_combined ON similarity_edges(combined_score DESC);
        "#,
    )?;

    // Add graph_authority column to pages
    let _ = self.conn.execute(
        "ALTER TABLE pages ADD COLUMN graph_authority REAL NOT NULL DEFAULT 0.0",
        [],
    );

    Ok(())
}
```

In `init_schema`, add after the `version < 3` block:

```rust
if version < 4 {
    self.migrate_v3_to_v4()?;
    if version >= 1 {
        self.conn
            .execute("UPDATE schema_version SET version = 4", [])?;
    } else {
        self.conn
            .execute("INSERT INTO schema_version (version) VALUES (4)", [])?;
    }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --lib indexer::fts::tests::test_migrate_to_v4_creates_graph_tables`
Expected: PASS

- [ ] **Step 5: Run all existing FTS tests to verify no regressions**

Run: `cargo test --lib indexer::fts::tests`
Expected: All existing tests still pass.

- [ ] **Step 6: Commit**

```bash
git add src/indexer/fts.rs
git commit -m "feat: add schema migration v4 for graph tables (link_edges, entities, page_entities, similarity_edges)"
```

---

## Task 2: Graph Module — Link Edge Storage and Queries

**Files:**
- Create: `src/indexer/graph.rs`
- Modify: `src/indexer/mod.rs`

- [ ] **Step 1: Create graph module with link edge storage and query functions, plus tests**

Create `src/indexer/graph.rs`:

```rust
use anyhow::Result;
use rusqlite::{params, Connection};

/// Store outbound links from a page.
/// Replaces any existing edges for the source page.
pub fn store_link_edges(
    conn: &Connection,
    source_page_id: &str,
    links: &[(String, Option<String>)], // (target_url, anchor_text)
) -> Result<usize> {
    // Clear old edges for this source
    conn.execute(
        "DELETE FROM link_edges WHERE source_page_id = ?1",
        params![source_page_id],
    )?;

    let mut count = 0;
    for (target_url, anchor_text) in links {
        conn.execute(
            "INSERT OR IGNORE INTO link_edges (source_page_id, target_url, anchor_text) VALUES (?1, ?2, ?3)",
            params![source_page_id, target_url, anchor_text],
        )?;
        count += 1;
    }
    Ok(count)
}

/// Get backlinks: pages that link to the given URL.
pub fn get_backlinks(
    conn: &Connection,
    target_url: &str,
    limit: usize,
) -> Result<Vec<LinkEdge>> {
    let mut stmt = conn.prepare(
        r#"SELECT le.source_page_id, p.url, p.title, le.anchor_text
           FROM link_edges le
           JOIN pages p ON p.page_id = le.source_page_id
           WHERE le.target_url = ?1
           LIMIT ?2"#,
    )?;

    let results = stmt.query_map(params![target_url, limit as i64], |row| {
        Ok(LinkEdge {
            source_page_id: row.get(0)?,
            source_url: row.get(1)?,
            source_title: row.get(2)?,
            anchor_text: row.get(3)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Get outlinks: pages that the given page links to.
pub fn get_outlinks(
    conn: &Connection,
    source_page_id: &str,
    limit: usize,
) -> Result<Vec<OutLink>> {
    let mut stmt = conn.prepare(
        r#"SELECT le.target_url, le.anchor_text, p.title
           FROM link_edges le
           LEFT JOIN pages p ON p.url = le.target_url
           WHERE le.source_page_id = ?1
           LIMIT ?2"#,
    )?;

    let results = stmt.query_map(params![source_page_id, limit as i64], |row| {
        Ok(OutLink {
            target_url: row.get(0)?,
            anchor_text: row.get(1)?,
            target_title: row.get(2)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Get the in-degree count for a URL (number of pages linking to it).
pub fn get_in_degree(conn: &Connection, target_url: &str) -> Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM link_edges WHERE target_url = ?1",
        params![target_url],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

/// Get link edge count for stats.
pub fn get_link_edge_count(conn: &Connection) -> Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM link_edges",
        [],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

/// Delete all link edges for a given source page.
pub fn delete_link_edges_for_page(conn: &Connection, source_page_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM link_edges WHERE source_page_id = ?1",
        params![source_page_id],
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LinkEdge {
    pub source_page_id: String,
    pub source_url: String,
    pub source_title: String,
    pub anchor_text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OutLink {
    pub target_url: String,
    pub anchor_text: Option<String>,
    pub target_title: Option<String>,
}

/// Compute PageRank over the internal link graph and update pages.graph_authority.
///
/// Only considers links where the target_url matches a known page in the index.
/// Uses iterative PageRank with damping factor 0.85.
///
/// Note: at personal scale (hundreds to low thousands of pages), PageRank may
/// not produce meaningful differentiation. In-degree is stored as a fallback
/// signal via the graph_authority column.
pub fn compute_pagerank(conn: &Connection, damping: f64, max_iterations: usize) -> Result<usize> {
    // Get all pages
    let mut stmt = conn.prepare("SELECT url FROM pages")?;
    let urls: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    let n = urls.len();
    if n == 0 {
        return Ok(0);
    }

    // Build URL -> index mapping
    let url_to_idx: std::collections::HashMap<String, usize> = urls
        .iter()
        .enumerate()
        .map(|(i, u)| (u.clone(), i))
        .collect();

    // Build adjacency: for each page, which pages does it link to (internal only)?
    let mut outlinks: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut stmt = conn.prepare(
        "SELECT le.source_page_id, le.target_url FROM link_edges le JOIN pages p ON p.page_id = le.source_page_id",
    )?;
    let edges: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    // Map source_page_id -> url for lookup
    let mut page_id_to_idx: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut stmt = conn.prepare("SELECT page_id, url FROM pages")?;
    let page_id_urls: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    for (page_id, url) in &page_id_urls {
        if let Some(&idx) = url_to_idx.get(url) {
            page_id_to_idx.insert(page_id.clone(), idx);
        }
    }

    for (source_page_id, target_url) in &edges {
        if let (Some(&src_idx), Some(&tgt_idx)) =
            (page_id_to_idx.get(source_page_id), url_to_idx.get(target_url))
        {
            outlinks[src_idx].push(tgt_idx);
        }
    }

    // Iterative PageRank
    let mut scores = vec![1.0 / n as f64; n];
    let base = (1.0 - damping) / n as f64;

    for _iter in 0..max_iterations {
        let mut new_scores = vec![base; n];

        for (i, links) in outlinks.iter().enumerate() {
            if links.is_empty() {
                // Dangling node: distribute evenly
                let share = damping * scores[i] / n as f64;
                for s in new_scores.iter_mut() {
                    *s += share;
                }
            } else {
                let share = damping * scores[i] / links.len() as f64;
                for &target in links {
                    new_scores[target] += share;
                }
            }
        }

        // Check convergence
        let max_delta = scores
            .iter()
            .zip(new_scores.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f64, f64::max);

        scores = new_scores;

        if max_delta < 0.001 {
            break;
        }
    }

    // Normalize to 0.0-1.0
    let max_score = scores.iter().cloned().fold(0.0f64, f64::max);
    if max_score > 0.0 {
        for s in scores.iter_mut() {
            *s /= max_score;
        }
    }

    // Write back to pages table
    for (url, &score) in urls.iter().zip(scores.iter()) {
        conn.execute(
            "UPDATE pages SET graph_authority = ?1 WHERE url = ?2",
            params![score, url],
        )?;
    }

    Ok(n)
}

/// Get graph_authority for a URL. Returns 0.0 if not found.
pub fn get_graph_authority(conn: &Connection, url: &str) -> Result<f64> {
    let result = conn.query_row(
        "SELECT graph_authority FROM pages WHERE url = ?1",
        params![url],
        |row| row.get::<_, f64>(0),
    );
    match result {
        Ok(v) => Ok(v),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(0.0),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::fts::{FtsDocument, FtsIndex};
    use uuid::Uuid;

    fn setup_test_db() -> FtsIndex {
        let conn = Connection::open_in_memory().unwrap();
        FtsIndex::new(conn).unwrap()
    }

    fn insert_test_page(fts: &FtsIndex, url: &str, title: &str) -> String {
        let page_id = Uuid::new_v4();
        let doc = FtsDocument {
            page_id,
            url: url.to_string(),
            title: title.to_string(),
            description: String::new(),
            content: format!("Content for {}", title),
            quality_score: 0.8,
            heading_count: 1,
            content_simhash: 0,
        };
        fts.index_document(&doc, &format!("hash_{}", url)).unwrap();
        page_id.to_string()
    }

    #[test]
    fn test_store_and_query_link_edges() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_a_id = insert_test_page(&fts, "https://a.com/1", "Page A");
        let _page_b_id = insert_test_page(&fts, "https://b.com/1", "Page B");

        let links = vec![
            ("https://b.com/1".to_string(), Some("Link to B".to_string())),
            ("https://c.com/1".to_string(), None),
        ];

        let count = store_link_edges(conn, &page_a_id, &links).unwrap();
        assert_eq!(count, 2);

        // Check edge count
        assert_eq!(get_link_edge_count(conn).unwrap(), 2);

        // Check backlinks to b.com
        let backlinks = get_backlinks(conn, "https://b.com/1", 10).unwrap();
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0].source_url, "https://a.com/1");
        assert_eq!(backlinks[0].anchor_text, Some("Link to B".to_string()));

        // Check outlinks from page A
        let outlinks = get_outlinks(conn, &page_a_id, 10).unwrap();
        assert_eq!(outlinks.len(), 2);

        // Check in-degree
        assert_eq!(get_in_degree(conn, "https://b.com/1").unwrap(), 1);
        assert_eq!(get_in_degree(conn, "https://a.com/1").unwrap(), 0);
    }

    #[test]
    fn test_store_link_edges_replaces_old() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_id = insert_test_page(&fts, "https://a.com/1", "Page A");

        let links1 = vec![("https://b.com/1".to_string(), None)];
        store_link_edges(conn, &page_id, &links1).unwrap();
        assert_eq!(get_link_edge_count(conn).unwrap(), 1);

        // Replace with new links
        let links2 = vec![
            ("https://c.com/1".to_string(), None),
            ("https://d.com/1".to_string(), None),
        ];
        store_link_edges(conn, &page_id, &links2).unwrap();
        assert_eq!(get_link_edge_count(conn).unwrap(), 2);

        // Old link should be gone
        assert_eq!(get_in_degree(conn, "https://b.com/1").unwrap(), 0);
    }

    #[test]
    fn test_pagerank_simple_graph() {
        let fts = setup_test_db();
        let conn = fts.conn();

        // Create 3 pages: A -> B -> C, A -> C
        let page_a = insert_test_page(&fts, "https://example.com/a", "Page A");
        let page_b = insert_test_page(&fts, "https://example.com/b", "Page B");
        let _page_c = insert_test_page(&fts, "https://example.com/c", "Page C");

        store_link_edges(conn, &page_a, &[
            ("https://example.com/b".to_string(), None),
            ("https://example.com/c".to_string(), None),
        ]).unwrap();
        store_link_edges(conn, &page_b, &[
            ("https://example.com/c".to_string(), None),
        ]).unwrap();

        let pages_updated = compute_pagerank(conn, 0.85, 100).unwrap();
        assert_eq!(pages_updated, 3);

        // Page C should have highest authority (most inlinks)
        let auth_a = get_graph_authority(conn, "https://example.com/a").unwrap();
        let auth_b = get_graph_authority(conn, "https://example.com/b").unwrap();
        let auth_c = get_graph_authority(conn, "https://example.com/c").unwrap();

        assert!(auth_c > auth_b, "C ({}) should outrank B ({})", auth_c, auth_b);
        assert!(auth_c > auth_a, "C ({}) should outrank A ({})", auth_c, auth_a);
        // C is the normalized max
        assert!((auth_c - 1.0).abs() < 0.01, "C should be ~1.0 (max), got {}", auth_c);
    }

    #[test]
    fn test_pagerank_empty_graph() {
        let fts = setup_test_db();
        let conn = fts.conn();
        let pages_updated = compute_pagerank(conn, 0.85, 100).unwrap();
        assert_eq!(pages_updated, 0);
    }

    #[test]
    fn test_delete_link_edges() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_id = insert_test_page(&fts, "https://a.com/1", "A");
        store_link_edges(conn, &page_id, &[("https://b.com/1".to_string(), None)]).unwrap();
        assert_eq!(get_link_edge_count(conn).unwrap(), 1);

        delete_link_edges_for_page(conn, &page_id).unwrap();
        assert_eq!(get_link_edge_count(conn).unwrap(), 0);
    }
}
```

- [ ] **Step 2: Register graph module in mod.rs**

In `src/indexer/mod.rs`, add after `pub mod vec_store;`:

```rust
pub mod graph;
```

- [ ] **Step 3: Run tests**

Run: `cargo test --lib indexer::graph::tests`
Expected: All tests pass.

- [ ] **Step 4: Commit**

```bash
git add src/indexer/graph.rs src/indexer/mod.rs
git commit -m "feat: add graph module with link edge storage, queries, and PageRank"
```

---

## Task 3: Link Extractor — Structured Link Data

**Files:**
- Modify: `src/crawler/link_extractor.rs`

- [ ] **Step 1: Write test for extract_links_with_anchors**

Add to the test module in `src/crawler/link_extractor.rs`:

```rust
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

    let links = extractor.extract_links_with_anchors(html, "https://example.com/start");

    assert!(links.iter().any(|(u, a)| u == "https://example.com/page1" && a.as_deref() == Some("First Page")));
    assert!(links.iter().any(|(u, a)| u == "https://example.com/page2" && a.as_deref() == Some("Second Page")));
    // other.com should be filtered out by SameHost scope
    assert!(!links.iter().any(|(u, _)| u.contains("other.com")));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib crawler::link_extractor::tests::test_extract_links_with_anchors`
Expected: FAIL — method doesn't exist.

- [ ] **Step 3: Implement extract_links_with_anchors**

Add to `impl LinkExtractor` in `src/crawler/link_extractor.rs`:

```rust
/// Extract links with their anchor text. Returns (resolved_url, anchor_text) pairs.
/// Anchor text is None if the link has no text content.
pub fn extract_links_with_anchors(&self, html: &str, base_url: &str) -> Vec<(String, Option<String>)> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("a[href]").unwrap();
    let base = match Url::parse(base_url) {
        Ok(u) => u,
        Err(_) => return Vec::new(),
    };

    let mut links = std::collections::HashMap::new();

    for element in document.select(&selector) {
        if let Some(href) = element.value().attr("href") {
            if let Some(url) = self.resolve_and_filter(&base, href) {
                let anchor = element.text().collect::<String>();
                let anchor = anchor.trim().to_string();
                let anchor = if anchor.is_empty() { None } else { Some(anchor) };
                // Keep first anchor text seen per URL
                links.entry(url).or_insert(anchor);
            }
        }
    }

    links.into_iter().collect()
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --lib crawler::link_extractor::tests::test_extract_links_with_anchors`
Expected: PASS

- [ ] **Step 5: Run all link extractor tests**

Run: `cargo test --lib crawler::link_extractor::tests`
Expected: All pass.

- [ ] **Step 6: Commit**

```bash
git add src/crawler/link_extractor.rs
git commit -m "feat: add extract_links_with_anchors for structured link data"
```

---

## Task 4: Populate Link Graph During Indexing

**Files:**
- Modify: `src/indexer/engine.rs`

- [ ] **Step 1: Add link_extractor to IndexEngine and populate link_edges in index_page**

In `src/indexer/engine.rs`, add the import at the top:

```rust
use crate::crawler::link_extractor::LinkExtractor;
use crate::indexer::graph;
```

Add `link_extractor: LinkExtractor` field to the `IndexEngine` struct:

```rust
pub struct IndexEngine {
    #[allow(dead_code)]
    config: IndexConfig,
    ollama: OllamaClient,
    fts: FtsIndex,
    storage: ContentStorage,
    text_extractor: TextExtractor,
    chunker: Chunker,
    link_extractor: LinkExtractor,
}
```

In `IndexEngine::new`, construct the link extractor (using `DomainScope::Any` since we want all outbound links stored):

```rust
use crate::crawler::link_extractor::DomainScope;

// After existing initialization...
let link_extractor = LinkExtractor::new(DomainScope::Any, &[]);
```

And include it in the `Ok(Self { ... })` return.

In `index_page`, after the line `let html = self.storage.read(content_hash)?;` and before `let extracted = self.text_extractor.extract(&html, url);`, extract structured links:

```rust
let structured_links = self.link_extractor.extract_links_with_anchors(&html, url);
```

Then after the FTS document is indexed (after the line `self.fts.index_document(&fts_doc, content_hash)?;` — this appears in both the FTS-only path and the full pipeline path), store link edges. Add in **both** the FTS-only return path and the full pipeline path:

```rust
// Store link edges (graph layer 1)
if let Err(e) = graph::store_link_edges(
    self.fts.conn(),
    &page_id.to_string(),
    &structured_links,
) {
    warn!("Failed to store link edges for {}: {}", url, e);
}
```

- [ ] **Step 2: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 3: Run existing engine tests**

Run: `cargo test --lib indexer::engine::tests`
Expected: All pass.

- [ ] **Step 4: Commit**

```bash
git add src/indexer/engine.rs
git commit -m "feat: populate link_edges during page indexing"
```

---

## Task 5: Entity Extractor — Heuristic Extraction

**Files:**
- Create: `src/indexer/entity_extractor.rs`
- Modify: `src/indexer/mod.rs`

- [ ] **Step 1: Create entity_extractor.rs with heuristic extraction and entity storage**

Create `src/indexer/entity_extractor.rs`:

```rust
use anyhow::Result;
use rusqlite::{params, Connection};

/// An extracted entity with metadata.
#[derive(Debug, Clone)]
pub struct ExtractedEntity {
    pub name: String,
    pub entity_type: String,
    pub confidence: f64,
    pub source: String,
}

/// Extract entities from page content using heuristics.
///
/// Extracts from headings, bold text, and title using capitalization patterns
/// and known entity type markers.
pub fn extract_entities_heuristic(
    title: &str,
    headings: &[String],
    content: &str,
) -> Vec<ExtractedEntity> {
    let mut entities = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // Extract from title
    for entity in extract_capitalized_sequences(title) {
        let key = entity.to_lowercase();
        if !seen.contains(&key) && is_plausible_entity(&entity) {
            let entity_type = classify_entity_type(&entity);
            seen.insert(key);
            entities.push(ExtractedEntity {
                name: entity,
                entity_type,
                confidence: 0.8,
                source: "heuristic".to_string(),
            });
        }
    }

    // Extract from headings
    for heading in headings {
        for entity in extract_capitalized_sequences(heading) {
            let key = entity.to_lowercase();
            if !seen.contains(&key) && is_plausible_entity(&entity) {
                let entity_type = classify_entity_type(&entity);
                seen.insert(key);
                entities.push(ExtractedEntity {
                    name: entity,
                    entity_type,
                    confidence: 0.7,
                    source: "heuristic".to_string(),
                });
            }
        }
    }

    // Extract from content — only strong signals (multi-word capitalized sequences)
    for entity in extract_capitalized_sequences(content) {
        let key = entity.to_lowercase();
        if !seen.contains(&key) && entity.contains(' ') && is_plausible_entity(&entity) {
            let entity_type = classify_entity_type(&entity);
            seen.insert(key);
            entities.push(ExtractedEntity {
                name: entity,
                entity_type,
                confidence: 0.5,
                source: "heuristic".to_string(),
            });
        }
    }

    entities
}

/// Extract sequences of capitalized words that aren't sentence-initial.
fn extract_capitalized_sequences(text: &str) -> Vec<String> {
    let mut sequences = Vec::new();

    for sentence in text.split(['.', '!', '?', '\n']) {
        let words: Vec<&str> = sentence.split_whitespace().collect();
        if words.len() < 2 {
            continue;
        }

        // Skip the first word of each sentence (always capitalized)
        let mut i = 1;
        while i < words.len() {
            if starts_with_uppercase(words[i]) && !is_stop_word(words[i]) {
                // Collect consecutive capitalized words
                let start = i;
                while i < words.len() && starts_with_uppercase(words[i]) && !is_stop_word(words[i]) {
                    i += 1;
                }
                // Also include connecting words like "of", "the" if surrounded by caps
                if i < words.len() && is_connecting_word(words[i]) && i + 1 < words.len() && starts_with_uppercase(words[i + 1]) {
                    i += 1;
                    while i < words.len() && starts_with_uppercase(words[i]) && !is_stop_word(words[i]) {
                        i += 1;
                    }
                }

                let seq: String = words[start..i].join(" ");
                let cleaned = seq.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
                if !cleaned.is_empty() && cleaned.len() >= 2 {
                    sequences.push(cleaned);
                }
            } else {
                i += 1;
            }
        }
    }

    sequences
}

fn starts_with_uppercase(word: &str) -> bool {
    word.chars().next().map_or(false, |c| c.is_uppercase())
}

fn is_stop_word(word: &str) -> bool {
    matches!(word.to_lowercase().as_str(), "the" | "a" | "an" | "and" | "or" | "but" | "is" | "are" | "was" | "were" | "in" | "on" | "at" | "to" | "for" | "with" | "by" | "from" | "as" | "it" | "its" | "this" | "that" | "these" | "those" | "be" | "been" | "has" | "have" | "had" | "do" | "does" | "did" | "will" | "would" | "could" | "should" | "may" | "might" | "can" | "not" | "no" | "if" | "then" | "than" | "so" | "very" | "just" | "also" | "about")
}

fn is_connecting_word(word: &str) -> bool {
    matches!(word.to_lowercase().as_str(), "of" | "the" | "and" | "for" | "in" | "on" | "at")
}

fn is_plausible_entity(name: &str) -> bool {
    // Must be at least 2 chars
    if name.len() < 2 {
        return false;
    }
    // Reject all-uppercase short strings (likely abbreviations that aren't entities)
    if name.len() <= 3 && name.chars().all(|c| c.is_uppercase()) {
        return false;
    }
    // Reject single common words
    let lower = name.to_lowercase();
    let single_word_rejects = [
        "january", "february", "march", "april", "may", "june", "july",
        "august", "september", "october", "november", "december",
        "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday",
        "however", "therefore", "meanwhile", "furthermore", "additionally",
        "according", "although", "because", "since", "while", "after", "before",
        "here", "there", "now", "then",
    ];
    if !name.contains(' ') && single_word_rejects.contains(&lower.as_str()) {
        return false;
    }
    true
}

/// Classify entity type based on simple markers.
fn classify_entity_type(name: &str) -> String {
    let lower = name.to_lowercase();

    // Organization markers
    let org_markers = ["inc", "corp", "llc", "ltd", "foundation", "institute",
                       "university", "college", "association", "company", "group"];
    if org_markers.iter().any(|m| lower.contains(m)) {
        return "org".to_string();
    }

    // Technology markers
    let tech_markers = ["api", "sdk", "framework", "library", "protocol",
                        "database", "server", "engine", "platform"];
    if tech_markers.iter().any(|m| lower.contains(m)) {
        return "technology".to_string();
    }

    // Default to concept
    "concept".to_string()
}

/// Canonicalize an entity name for dedup: lowercase + whitespace normalization.
pub fn canonicalize(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Store extracted entities for a page, upserting the entities table.
pub fn store_page_entities(
    conn: &Connection,
    page_id: &str,
    entities: &[ExtractedEntity],
) -> Result<usize> {
    // Clear old entity associations for this page
    conn.execute(
        "DELETE FROM page_entities WHERE page_id = ?1",
        params![page_id],
    )?;

    let mut count = 0;
    for entity in entities {
        let canonical = canonicalize(&entity.name);

        // Upsert entity
        conn.execute(
            r#"INSERT INTO entities (name, entity_type, canonical_name)
               VALUES (?1, ?2, ?3)
               ON CONFLICT(canonical_name, entity_type) DO UPDATE SET
                   name = CASE WHEN ?4 > (SELECT MAX(pe.confidence) FROM page_entities pe
                       JOIN entities e ON e.entity_id = pe.entity_id
                       WHERE e.canonical_name = ?3 AND e.entity_type = ?2)
                   THEN ?1 ELSE entities.name END"#,
            params![entity.name, entity.entity_type, canonical, entity.confidence],
        )?;

        // Get entity_id
        let entity_id: i64 = conn.query_row(
            "SELECT entity_id FROM entities WHERE canonical_name = ?1 AND entity_type = ?2",
            params![canonical, entity.entity_type],
            |row| row.get(0),
        )?;

        // Insert page-entity association
        conn.execute(
            r#"INSERT OR REPLACE INTO page_entities (page_id, entity_id, mention_count, source, confidence)
               VALUES (?1, ?2, ?3, ?4, ?5)"#,
            params![page_id, entity_id, 1, entity.source, entity.confidence],
        )?;
        count += 1;
    }

    Ok(count)
}

/// Get entities for a page.
pub fn get_page_entities(conn: &Connection, page_id: &str) -> Result<Vec<PageEntity>> {
    let mut stmt = conn.prepare(
        r#"SELECT e.entity_id, e.name, e.entity_type, pe.mention_count, pe.source, pe.confidence
           FROM page_entities pe
           JOIN entities e ON e.entity_id = pe.entity_id
           WHERE pe.page_id = ?1
           ORDER BY pe.confidence DESC"#,
    )?;

    let results = stmt.query_map(params![page_id], |row| {
        Ok(PageEntity {
            entity_id: row.get(0)?,
            name: row.get(1)?,
            entity_type: row.get(2)?,
            mention_count: row.get(3)?,
            source: row.get(4)?,
            confidence: row.get(5)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Get pages that share an entity.
pub fn get_pages_for_entity(conn: &Connection, entity_id: i64, limit: usize) -> Result<Vec<EntityPage>> {
    let mut stmt = conn.prepare(
        r#"SELECT pe.page_id, p.url, p.title, pe.mention_count, pe.confidence
           FROM page_entities pe
           JOIN pages p ON p.page_id = pe.page_id
           WHERE pe.entity_id = ?1
           ORDER BY pe.confidence DESC
           LIMIT ?2"#,
    )?;

    let results = stmt.query_map(params![entity_id, limit as i64], |row| {
        Ok(EntityPage {
            page_id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            mention_count: row.get(3)?,
            confidence: row.get(4)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Search entities by name (prefix match).
pub fn search_entities(conn: &Connection, query: &str, limit: usize) -> Result<Vec<EntityInfo>> {
    let pattern = format!("%{}%", query.to_lowercase());
    let mut stmt = conn.prepare(
        r#"SELECT e.entity_id, e.name, e.entity_type,
                  COUNT(pe.page_id) as page_count
           FROM entities e
           LEFT JOIN page_entities pe ON pe.entity_id = e.entity_id
           WHERE e.canonical_name LIKE ?1
           GROUP BY e.entity_id
           ORDER BY page_count DESC
           LIMIT ?2"#,
    )?;

    let results = stmt.query_map(params![pattern, limit as i64], |row| {
        Ok(EntityInfo {
            entity_id: row.get(0)?,
            name: row.get(1)?,
            entity_type: row.get(2)?,
            page_count: row.get(3)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Get entities shared between two pages.
pub fn get_shared_entities(conn: &Connection, page_id_a: &str, page_id_b: &str) -> Result<Vec<EntityInfo>> {
    let mut stmt = conn.prepare(
        r#"SELECT e.entity_id, e.name, e.entity_type,
                  COUNT(DISTINCT pe_all.page_id) as page_count
           FROM page_entities pe_a
           JOIN page_entities pe_b ON pe_a.entity_id = pe_b.entity_id
           JOIN entities e ON e.entity_id = pe_a.entity_id
           LEFT JOIN page_entities pe_all ON pe_all.entity_id = e.entity_id
           WHERE pe_a.page_id = ?1 AND pe_b.page_id = ?2
           GROUP BY e.entity_id
           ORDER BY page_count DESC"#,
    )?;

    let results = stmt.query_map(params![page_id_a, page_id_b], |row| {
        Ok(EntityInfo {
            entity_id: row.get(0)?,
            name: row.get(1)?,
            entity_type: row.get(2)?,
            page_count: row.get(3)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Get total entity count.
pub fn get_entity_count(conn: &Connection) -> Result<usize> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM entities", [], |row| row.get(0))?;
    Ok(count as usize)
}

#[derive(Debug, Clone)]
pub struct PageEntity {
    pub entity_id: i64,
    pub name: String,
    pub entity_type: String,
    pub mention_count: i64,
    pub source: String,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct EntityPage {
    pub page_id: String,
    pub url: String,
    pub title: String,
    pub mention_count: i64,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct EntityInfo {
    pub entity_id: i64,
    pub name: String,
    pub entity_type: String,
    pub page_count: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::fts::{FtsDocument, FtsIndex};
    use uuid::Uuid;

    fn setup_test_db() -> FtsIndex {
        let conn = Connection::open_in_memory().unwrap();
        FtsIndex::new(conn).unwrap()
    }

    fn insert_test_page(fts: &FtsIndex, url: &str, title: &str) -> String {
        let page_id = Uuid::new_v4();
        let doc = FtsDocument {
            page_id,
            url: url.to_string(),
            title: title.to_string(),
            description: String::new(),
            content: format!("Content for {}", title),
            quality_score: 0.8,
            heading_count: 1,
            content_simhash: 0,
        };
        fts.index_document(&doc, &format!("hash_{}", url)).unwrap();
        page_id.to_string()
    }

    #[test]
    fn test_extract_entities_from_headings() {
        let entities = extract_entities_heuristic(
            "Understanding Mozilla Firefox",
            &["Open Source Software".to_string(), "Web Browser History".to_string()],
            "Some content about browsers.",
        );

        let names: Vec<&str> = entities.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"Mozilla Firefox"), "Should extract 'Mozilla Firefox' from title, got: {:?}", names);
        assert!(names.contains(&"Open Source Software"), "Should extract 'Open Source Software', got: {:?}", names);
    }

    #[test]
    fn test_extract_entities_multi_word_from_content() {
        let entities = extract_entities_heuristic(
            "Intro",
            &[],
            "This article discusses the Mozilla Foundation and its work on Firefox. The Linux Foundation also contributes.",
        );

        let names: Vec<&str> = entities.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"Mozilla Foundation"), "Should find 'Mozilla Foundation', got: {:?}", names);
        assert!(names.contains(&"Linux Foundation"), "Should find 'Linux Foundation', got: {:?}", names);
    }

    #[test]
    fn test_canonicalize() {
        assert_eq!(canonicalize("Mozilla  Foundation"), "mozilla foundation");
        assert_eq!(canonicalize("  Rust  "), "rust");
    }

    #[test]
    fn test_classify_entity_type() {
        assert_eq!(classify_entity_type("Mozilla Foundation"), "org");
        assert_eq!(classify_entity_type("REST API"), "technology");
        assert_eq!(classify_entity_type("Climate Change"), "concept");
    }

    #[test]
    fn test_store_and_query_entities() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_a = insert_test_page(&fts, "https://a.com/1", "Page A");
        let page_b = insert_test_page(&fts, "https://b.com/1", "Page B");

        let entities_a = vec![
            ExtractedEntity { name: "Rust".to_string(), entity_type: "technology".to_string(), confidence: 0.8, source: "heuristic".to_string() },
            ExtractedEntity { name: "Mozilla Foundation".to_string(), entity_type: "org".to_string(), confidence: 0.7, source: "heuristic".to_string() },
        ];
        let entities_b = vec![
            ExtractedEntity { name: "Rust".to_string(), entity_type: "technology".to_string(), confidence: 0.9, source: "heuristic".to_string() },
        ];

        store_page_entities(conn, &page_a, &entities_a).unwrap();
        store_page_entities(conn, &page_b, &entities_b).unwrap();

        // Check entity count
        assert_eq!(get_entity_count(conn).unwrap(), 2);

        // Check page A's entities
        let page_a_entities = get_page_entities(conn, &page_a).unwrap();
        assert_eq!(page_a_entities.len(), 2);

        // Check shared entities
        let shared = get_shared_entities(conn, &page_a, &page_b).unwrap();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0].name, "Rust");

        // Search entities
        let results = search_entities(conn, "rust", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].page_count, 2);
    }
}
```

- [ ] **Step 2: Register module in mod.rs**

Add to `src/indexer/mod.rs`:

```rust
pub mod entity_extractor;
```

- [ ] **Step 3: Run tests**

Run: `cargo test --lib indexer::entity_extractor::tests`
Expected: All pass.

- [ ] **Step 4: Commit**

```bash
git add src/indexer/entity_extractor.rs src/indexer/mod.rs
git commit -m "feat: add entity extractor with heuristic NER and entity storage"
```

---

## Task 6: Populate Entity Graph During Indexing

**Files:**
- Modify: `src/indexer/engine.rs`

- [ ] **Step 1: Add entity extraction to index_page**

In `src/indexer/engine.rs`, add the import:

```rust
use crate::indexer::entity_extractor;
```

In `index_page`, after storing link edges (in both the FTS-only path and the full pipeline path), add entity extraction:

```rust
// Extract and store entities (graph layer 2)
let entities = entity_extractor::extract_entities_heuristic(
    &extracted.title,
    &extracted.headings,
    &extracted.content,
);
if !entities.is_empty() {
    if let Err(e) = entity_extractor::store_page_entities(
        self.fts.conn(),
        &page_id.to_string(),
        &entities,
    ) {
        warn!("Failed to store entities for {}: {}", url, e);
    }
}
```

- [ ] **Step 2: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 3: Commit**

```bash
git add src/indexer/engine.rs
git commit -m "feat: populate entity graph during page indexing"
```

---

## Task 7: Graph Config

**Files:**
- Modify: `src/config.rs`

- [ ] **Step 1: Add GraphConfig to IndexConfig**

In `src/config.rs`, add the graph config struct:

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphConfig {
    #[serde(default = "default_graph_enabled")]
    pub enabled: bool,
    #[serde(default = "default_authority_weight")]
    pub authority_weight: f64,
    #[serde(default = "default_entity_weight")]
    pub entity_weight: f64,
    #[serde(default = "default_cohesion_weight")]
    pub cohesion_weight: f64,
}

fn default_graph_enabled() -> bool {
    true
}

fn default_authority_weight() -> f64 {
    0.3
}

fn default_entity_weight() -> f64 {
    0.3
}

fn default_cohesion_weight() -> f64 {
    0.4
}

impl Default for GraphConfig {
    fn default() -> Self {
        Self {
            enabled: default_graph_enabled(),
            authority_weight: default_authority_weight(),
            entity_weight: default_entity_weight(),
            cohesion_weight: default_cohesion_weight(),
        }
    }
}
```

Add the graph field to `IndexConfig`:

```rust
#[serde(default)]
pub graph: GraphConfig,
```

And include it in the `Default` impl for `IndexConfig`:

```rust
graph: GraphConfig::default(),
```

- [ ] **Step 2: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 3: Commit**

```bash
git add src/config.rs
git commit -m "feat: add graph configuration (weights, enable/disable)"
```

---

## Task 8: Similarity Graph — Batch k-NN Construction

**Files:**
- Modify: `src/indexer/graph.rs`

- [ ] **Step 1: Add similarity edge storage and batch construction functions with tests**

Append to `src/indexer/graph.rs`:

```rust
/// Build similarity graph edges by computing k-NN for each chunk.
/// Uses the existing vec_chunks embeddings via sqlite-vec.
pub fn build_similarity_graph(conn: &Connection, k: usize) -> Result<usize> {
    // Get all chunk rowids
    let mut stmt = conn.prepare("SELECT rowid FROM chunks ORDER BY rowid")?;
    let rowids: Vec<i64> = stmt
        .query_map([], |row| row.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    if rowids.is_empty() {
        return Ok(0);
    }

    // Clear existing similarity edges
    conn.execute("DELETE FROM similarity_edges", [])?;

    let mut edge_count = 0;

    for &rowid in &rowids {
        // Get the embedding for this chunk
        let embedding: Vec<u8> = match conn.query_row(
            "SELECT embedding FROM vec_chunks WHERE rowid = ?1",
            params![rowid],
            |row| row.get(0),
        ) {
            Ok(e) => e,
            Err(_) => continue,
        };

        // Find k+1 nearest neighbors (includes self)
        let mut stmt = conn.prepare(
            r#"SELECT v.rowid, v.distance
               FROM vec_chunks v
               WHERE v.embedding MATCH ?1
               AND k = ?2
               ORDER BY v.distance"#,
        )?;

        let neighbors: Vec<(i64, f64)> = stmt
            .query_map(params![embedding, (k + 1) as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .filter_map(|r| r.ok())
            .filter(|(nid, _)| *nid != rowid) // exclude self
            .take(k)
            .collect();
        drop(stmt);

        for (neighbor_id, distance) in neighbors {
            let score = 1.0 - distance; // cosine similarity
            if score <= 0.0 {
                continue;
            }

            // Canonical ordering: smaller id first
            let (a, b) = if rowid < neighbor_id {
                (rowid, neighbor_id)
            } else {
                (neighbor_id, rowid)
            };

            // Insert or update (keep highest score)
            conn.execute(
                r#"INSERT INTO similarity_edges (chunk_a, chunk_b, base_score)
                   VALUES (?1, ?2, ?3)
                   ON CONFLICT(chunk_a, chunk_b) DO UPDATE SET
                       base_score = MAX(similarity_edges.base_score, excluded.base_score)"#,
                params![a, b, score],
            )?;
            edge_count += 1;
        }
    }

    Ok(edge_count)
}

/// Reinforce similarity edges between chunks belonging to co-occurring search result URLs.
pub fn reinforce_search_results(
    conn: &Connection,
    result_urls: &[String],
    boost_delta: f64,
) -> Result<usize> {
    if result_urls.len() < 2 {
        return Ok(0);
    }

    let mut reinforced = 0;

    // For each pair of result URLs, find their chunks' similarity edges
    for i in 0..result_urls.len() {
        for j in (i + 1)..result_urls.len() {
            // Get chunk rowids for each URL
            let rowids_a = get_chunk_rowids(conn, &result_urls[i])?;
            let rowids_b = get_chunk_rowids(conn, &result_urls[j])?;

            // Boost similarity edges between their chunks
            for &a in &rowids_a {
                for &b in &rowids_b {
                    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
                    let updated = conn.execute(
                        r#"UPDATE similarity_edges
                           SET interaction_boost = interaction_boost + ?1,
                               last_reinforced = datetime('now')
                           WHERE chunk_a = ?2 AND chunk_b = ?3"#,
                        params![boost_delta, lo, hi],
                    )?;
                    reinforced += updated;
                }
            }
        }
    }

    Ok(reinforced)
}

/// Apply memory decay to all interaction boosts.
pub fn decay_interaction_boosts(conn: &Connection, decay_factor: f64) -> Result<usize> {
    let updated = conn.execute(
        r#"UPDATE similarity_edges
           SET interaction_boost = interaction_boost * ?1
           WHERE interaction_boost > 0.0"#,
        params![decay_factor],
    )?;

    // Zero out tiny boosts
    conn.execute(
        "UPDATE similarity_edges SET interaction_boost = 0.0 WHERE interaction_boost < 0.001",
        [],
    )?;

    Ok(updated)
}

/// Get similar chunks for a given chunk via similarity edges.
pub fn get_similar_chunks(
    conn: &Connection,
    chunk_rowid: i64,
    limit: usize,
) -> Result<Vec<SimilarChunk>> {
    let mut stmt = conn.prepare(
        r#"SELECT
               CASE WHEN se.chunk_a = ?1 THEN se.chunk_b ELSE se.chunk_a END as neighbor,
               se.combined_score,
               c.url,
               c.title,
               c.chunk_text
           FROM similarity_edges se
           JOIN chunks c ON c.rowid = CASE WHEN se.chunk_a = ?1 THEN se.chunk_b ELSE se.chunk_a END
           WHERE se.chunk_a = ?1 OR se.chunk_b = ?1
           ORDER BY se.combined_score DESC
           LIMIT ?2"#,
    )?;

    let results = stmt.query_map(params![chunk_rowid, limit as i64], |row| {
        Ok(SimilarChunk {
            chunk_rowid: row.get(0)?,
            combined_score: row.get(1)?,
            url: row.get(2)?,
            title: row.get(3)?,
            chunk_text: row.get(4)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Get similarity edge count.
pub fn get_similarity_edge_count(conn: &Connection) -> Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM similarity_edges",
        [],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

fn get_chunk_rowids(conn: &Connection, url: &str) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT rowid FROM chunks WHERE url = ?1")?;
    let rowids = stmt
        .query_map(params![url], |row| row.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rowids)
}

#[derive(Debug, Clone)]
pub struct SimilarChunk {
    pub chunk_rowid: i64,
    pub combined_score: f64,
    pub url: String,
    pub title: String,
    pub chunk_text: String,
}
```

Add these tests to the existing `#[cfg(test)] mod tests` block in `graph.rs`:

```rust
// Need sqlite-vec for similarity tests
use rusqlite::ffi::sqlite3_auto_extension;
use sqlite_vec::sqlite3_vec_init;
use crate::indexer::vec_store::{IndexedChunk, VecStore};
use zerocopy::AsBytes;

fn setup_test_db_with_vec() -> (FtsIndex, Connection) {
    unsafe {
        sqlite3_auto_extension(Some(std::mem::transmute(
            sqlite3_vec_init as *const (),
        )));
    }
    let conn = Connection::open_in_memory().unwrap();
    let fts = FtsIndex::new(conn).unwrap();
    // We need a second reference for VecStore, but since FtsIndex owns conn,
    // we use fts.conn() directly
    (fts, Connection::open_in_memory().unwrap()) // unused
}

#[test]
fn test_build_similarity_graph() {
    unsafe {
        sqlite3_auto_extension(Some(std::mem::transmute(
            sqlite3_vec_init as *const (),
        )));
    }
    let conn = Connection::open_in_memory().unwrap();
    let fts = FtsIndex::new(conn).unwrap();
    let vec_store = VecStore::new(fts.conn()).unwrap();

    let page_id = Uuid::new_v4();

    // Insert 3 chunks with embeddings that have known similarity
    let chunks = vec![
        IndexedChunk {
            id: "c1".to_string(), url: "https://a.com/1".to_string(),
            title: "A".to_string(), chunk_text: "Chunk 1".to_string(),
            chunk_index: 0, page_id, quality_score: 0.8, content_simhash: 0,
        },
        IndexedChunk {
            id: "c2".to_string(), url: "https://b.com/1".to_string(),
            title: "B".to_string(), chunk_text: "Chunk 2".to_string(),
            chunk_index: 0, page_id, quality_score: 0.8, content_simhash: 0,
        },
        IndexedChunk {
            id: "c3".to_string(), url: "https://c.com/1".to_string(),
            title: "C".to_string(), chunk_text: "Chunk 3".to_string(),
            chunk_index: 0, page_id, quality_score: 0.8, content_simhash: 0,
        },
    ];

    // Embeddings: c1 and c2 are similar, c3 is different
    let mut emb1 = vec![0.0f32; 768]; emb1[0] = 1.0; emb1[1] = 0.5;
    let mut emb2 = vec![0.0f32; 768]; emb2[0] = 0.9; emb2[1] = 0.6;
    let mut emb3 = vec![0.0f32; 768]; emb3[500] = 1.0;
    let embeddings = vec![emb1, emb2, emb3];

    vec_store.upsert_chunks(&chunks, &embeddings).unwrap();

    let edge_count = build_similarity_graph(fts.conn(), 2).unwrap();
    assert!(edge_count > 0, "Should have created edges, got {}", edge_count);

    let sim_count = get_similarity_edge_count(fts.conn()).unwrap();
    assert!(sim_count > 0, "Should have similarity edges in DB");
}

#[test]
fn test_decay_boosts() {
    let fts = setup_test_db();
    let conn = fts.conn();

    // Manually insert a similarity edge with a boost
    conn.execute(
        "INSERT INTO similarity_edges (chunk_a, chunk_b, base_score, interaction_boost) VALUES (1, 2, 0.9, 1.0)",
        [],
    ).unwrap();

    decay_interaction_boosts(conn, 0.95).unwrap();

    let boost: f64 = conn.query_row(
        "SELECT interaction_boost FROM similarity_edges WHERE chunk_a = 1 AND chunk_b = 2",
        [],
        |row| row.get(0),
    ).unwrap();
    assert!((boost - 0.95).abs() < 0.01, "Boost should decay to ~0.95, got {}", boost);
}
```

- [ ] **Step 2: Run tests**

Run: `cargo test --lib indexer::graph::tests`
Expected: All pass (both old and new tests).

- [ ] **Step 3: Commit**

```bash
git add src/indexer/graph.rs
git commit -m "feat: add similarity graph construction, reinforcement, and decay"
```

---

## Task 9: Graph-Enhanced RRF Fusion

**Files:**
- Modify: `src/indexer/search.rs`

- [ ] **Step 1: Add graph_rank field to HybridSearchResult and RrfEntry**

In `src/indexer/search.rs`, add to `HybridSearchResult`:

```rust
pub graph_rank: Option<usize>,
```

Add to `RrfEntry`:

```rust
rrf_graph: f64,
graph_rank: Option<usize>,
```

- [ ] **Step 2: Add graph score computation to HybridSearcher**

The `HybridSearcher` needs access to the DB connection for graph queries. Add a `conn` field:

```rust
pub struct HybridSearcher<'a> {
    ollama: &'a OllamaClient,
    vec_store: &'a VecStore<'a>,
    fts: &'a FtsIndex,
    graph_config: Option<crate::config::GraphConfig>,
}
```

Update `new` to accept optional config:

```rust
pub fn new(ollama: &'a OllamaClient, vec_store: &'a VecStore<'a>, fts: &'a FtsIndex) -> Self {
    Self { ollama, vec_store, fts, graph_config: None }
}

pub fn with_graph_config(mut self, config: crate::config::GraphConfig) -> Self {
    self.graph_config = Some(config);
    self
}
```

Add a method to compute graph scores for a set of URLs:

```rust
fn compute_graph_scores(&self, query: &str, urls: &[String]) -> HashMap<String, f64> {
    let config = match &self.graph_config {
        Some(c) if c.enabled => c,
        _ => return HashMap::new(),
    };

    let conn = self.fts.conn();
    let mut scores = HashMap::new();

    for url in urls {
        let authority = crate::indexer::graph::get_graph_authority(conn, url).unwrap_or(0.0);

        // Entity relevance: check if query matches any entity on this page
        let entity_relevance = self.compute_entity_relevance(conn, query, url);

        let graph_score = config.authority_weight * authority
            + config.entity_weight * entity_relevance;

        if graph_score > 0.0 {
            scores.insert(url.clone(), graph_score);
        }
    }

    scores
}

fn compute_entity_relevance(&self, conn: &Connection, query: &str, url: &str) -> f64 {
    // Get page_id for URL
    let page_id: Option<String> = conn.query_row(
        "SELECT page_id FROM pages WHERE url = ?1",
        params![url],
        |row| row.get(0),
    ).ok();

    let page_id = match page_id {
        Some(id) => id,
        None => return 0.0,
    };

    // Check if any entity on this page matches the query
    let query_lower = query.to_lowercase();
    let entities = crate::indexer::entity_extractor::get_page_entities(conn, &page_id)
        .unwrap_or_default();

    let mut max_relevance = 0.0;
    for entity in &entities {
        if entity.name.to_lowercase().contains(&query_lower)
            || query_lower.contains(&entity.name.to_lowercase())
        {
            let relevance = entity.confidence * (1.0 + (entity.mention_count as f64).ln());
            if relevance > max_relevance {
                max_relevance = relevance;
            }
        }
    }

    max_relevance.min(1.0)
}
```

- [ ] **Step 3: Integrate graph rank into reciprocal_rank_fusion**

In `reciprocal_rank_fusion`, after processing keyword results and before sorting, add graph scoring:

```rust
// Compute graph scores for all URLs
let all_urls: Vec<String> = url_scores.keys().cloned().collect();
let graph_scores = self.compute_graph_scores(query, &all_urls);

// Apply graph RRF scores
if !graph_scores.is_empty() {
    // Rank URLs by graph score
    let mut graph_ranked: Vec<(String, f64)> = graph_scores.into_iter().collect();
    graph_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());

    for (rank, (url, _score)) in graph_ranked.iter().enumerate() {
        if let Some(entry) = url_scores.get_mut(url) {
            entry.rrf_graph = 1.0 / (RRF_K + (rank + 1) as f64);
            entry.graph_rank = Some(rank + 1);
        }
    }
}
```

Update `compute_final_score` to include graph:

```rust
fn compute_final_score(entry: &RrfEntry, query: &str) -> f64 {
    let quality_boost = 0.5 + entry.quality_score as f64;
    let overlap_boost = 1.0 + 0.3 * compute_query_overlap(query, &entry.title, &entry.description);
    let title_boost = compute_title_boost(query, &entry.title);

    let (primary, secondary) = if entry.rrf_vector >= entry.rrf_keyword {
        (entry.rrf_vector, entry.rrf_keyword)
    } else {
        (entry.rrf_keyword, entry.rrf_vector)
    };
    let rrf_combined = primary + 0.5 * secondary + 0.3 * entry.rrf_graph;

    rrf_combined * quality_boost * overlap_boost * title_boost
}
```

Update the `HybridSearchResult` construction to include `graph_rank`:

```rust
graph_rank: entry.graph_rank,
```

And initialize `rrf_graph: 0.0` and `graph_rank: None` in all `RrfEntry` constructions.

Update all other places that construct `HybridSearchResult` (semantic_search, keyword_search) to include `graph_rank: None`.

- [ ] **Step 4: Update callers to pass graph config**

In `src/indexer/engine.rs`, update the `search` method to pass graph config:

```rust
pub async fn search(
    &self,
    query: &str,
    limit: usize,
    mode: SearchMode,
) -> Result<Vec<HybridSearchResult>> {
    let vec_store = self.vec_store()?;
    let searcher = HybridSearcher::new(&self.ollama, &vec_store, &self.fts)
        .with_graph_config(self.config.graph.clone());
    searcher.search(query, limit, mode).await
}
```

- [ ] **Step 5: Verify it compiles and existing tests pass**

Run: `cargo check && cargo test --lib indexer::search::tests`
Expected: All pass.

- [ ] **Step 6: Commit**

```bash
git add src/indexer/search.rs src/indexer/engine.rs
git commit -m "feat: integrate graph signals into RRF fusion (authority + entity relevance)"
```

---

## Task 10: MCP Tools — Graph Explore, Connections, Entities

**Files:**
- Modify: `src/mcp/server.rs`

- [ ] **Step 1: Add three new tools to handle_tools_list**

Add to the `tools` vec in `handle_tools_list`:

```rust
Tool {
    name: "graph_explore".to_string(),
    description: "Explore the graph neighborhood of a URL. Shows connected pages via links, shared entities, or similarity.".to_string(),
    input_schema: json!({
        "type": "object",
        "properties": {
            "url": {
                "type": "string",
                "description": "The URL to explore from"
            },
            "depth": {
                "type": "integer",
                "description": "How many hops to traverse (default: 1, max: 3)",
                "default": 1
            },
            "layer": {
                "type": "string",
                "enum": ["links", "entities", "similar", "all"],
                "description": "Which graph layer to explore",
                "default": "all"
            }
        },
        "required": ["url"]
    }),
},
Tool {
    name: "find_connections".to_string(),
    description: "Find connections between two URLs across all graph layers (shared links, shared entities, similarity).".to_string(),
    input_schema: json!({
        "type": "object",
        "properties": {
            "url_a": {
                "type": "string",
                "description": "First URL"
            },
            "url_b": {
                "type": "string",
                "description": "Second URL"
            }
        },
        "required": ["url_a", "url_b"]
    }),
},
Tool {
    name: "related_entities".to_string(),
    description: "Search for entities in the knowledge graph and find their associated pages.".to_string(),
    input_schema: json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Entity name to search for"
            },
            "limit": {
                "type": "integer",
                "description": "Maximum entities to return (default: 10)",
                "default": 10
            }
        },
        "required": ["query"]
    }),
},
```

- [ ] **Step 2: Add tool dispatch in handle_tools_call**

Add to the match in `handle_tools_call`:

```rust
"graph_explore" => self.tool_graph_explore(call_params.arguments).await,
"find_connections" => self.tool_find_connections(call_params.arguments).await,
"related_entities" => self.tool_related_entities(call_params.arguments).await,
```

- [ ] **Step 3: Implement the three tool methods**

Add these methods to `impl McpServer`:

```rust
async fn tool_graph_explore(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
    let engine = match self.get_engine().await {
        Some(e) => e,
        None => return Err(anyhow!("Search index not available.")),
    };

    let args = args.unwrap_or(json!({}));
    let url = args.get("url").and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing required parameter: url"))?;
    let depth = args.get("depth").and_then(|v| v.as_u64()).unwrap_or(1).min(3) as usize;
    let layer = args.get("layer").and_then(|v| v.as_str()).unwrap_or("all");

    let conn = engine.get_conn();
    let mut output = format!("Graph exploration from: {}\nDepth: {}, Layer: {}\n\n", url, depth, layer);

    // Get page_id for the URL
    let page_id: Option<String> = conn.query_row(
        "SELECT page_id FROM pages WHERE url = ?1",
        rusqlite::params![url],
        |row| row.get(0),
    ).ok();

    if layer == "links" || layer == "all" {
        output.push_str("## Link Graph\n\n");

        // Backlinks
        let backlinks = crate::indexer::graph::get_backlinks(conn, url, 10)?;
        if backlinks.is_empty() {
            output.push_str("No backlinks found.\n\n");
        } else {
            output.push_str(&format!("Backlinks ({}):\n", backlinks.len()));
            for bl in &backlinks {
                let anchor = bl.anchor_text.as_deref().unwrap_or("(no anchor)");
                output.push_str(&format!("  - {} [{}] (anchor: {})\n", bl.source_title, bl.source_url, anchor));
            }
            output.push('\n');
        }

        // Outlinks
        if let Some(ref pid) = page_id {
            let outlinks = crate::indexer::graph::get_outlinks(conn, pid, 10)?;
            if !outlinks.is_empty() {
                output.push_str(&format!("Outlinks ({}):\n", outlinks.len()));
                for ol in &outlinks {
                    let title = ol.target_title.as_deref().unwrap_or("(not indexed)");
                    let anchor = ol.anchor_text.as_deref().unwrap_or("(no anchor)");
                    output.push_str(&format!("  - {} [{}] (anchor: {})\n", title, ol.target_url, anchor));
                }
                output.push('\n');
            }
        }
    }

    if layer == "entities" || layer == "all" {
        output.push_str("## Entities\n\n");
        if let Some(ref pid) = page_id {
            let entities = crate::indexer::entity_extractor::get_page_entities(conn, pid)?;
            if entities.is_empty() {
                output.push_str("No entities found.\n\n");
            } else {
                for e in &entities {
                    output.push_str(&format!("  - {} ({}), confidence: {:.2}\n", e.name, e.entity_type, e.confidence));
                }
                output.push('\n');
            }
        }
    }

    if layer == "similar" || layer == "all" {
        output.push_str("## Similar Pages\n\n");
        // Get chunks for this URL and find similar chunks
        let chunk_rowids: Vec<i64> = conn.prepare("SELECT rowid FROM chunks WHERE url = ?1")?
            .query_map(rusqlite::params![url], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();

        let mut similar_urls = std::collections::HashMap::new();
        for rowid in &chunk_rowids {
            let similar = crate::indexer::graph::get_similar_chunks(conn, *rowid, 5)?;
            for s in similar {
                if s.url != url {
                    similar_urls.entry(s.url.clone())
                        .and_modify(|score: &mut f64| { if s.combined_score > *score { *score = s.combined_score; } })
                        .or_insert(s.combined_score);
                }
            }
        }

        if similar_urls.is_empty() {
            output.push_str("No similar pages found.\n\n");
        } else {
            let mut sorted: Vec<_> = similar_urls.into_iter().collect();
            sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
            for (sim_url, score) in sorted.iter().take(10) {
                output.push_str(&format!("  - {} (score: {:.4})\n", sim_url, score));
            }
            output.push('\n');
        }
    }

    Ok(vec![ToolContent::text(output)])
}

async fn tool_find_connections(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
    let engine = match self.get_engine().await {
        Some(e) => e,
        None => return Err(anyhow!("Search index not available.")),
    };

    let args = args.unwrap_or(json!({}));
    let url_a = args.get("url_a").and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing required parameter: url_a"))?;
    let url_b = args.get("url_b").and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing required parameter: url_b"))?;

    let conn = engine.get_conn();
    let mut output = format!("Connections between:\n  A: {}\n  B: {}\n\n", url_a, url_b);

    // Direct link check
    let page_a_id: Option<String> = conn.query_row(
        "SELECT page_id FROM pages WHERE url = ?1",
        rusqlite::params![url_a],
        |row| row.get(0),
    ).ok();
    let page_b_id: Option<String> = conn.query_row(
        "SELECT page_id FROM pages WHERE url = ?1",
        rusqlite::params![url_b],
        |row| row.get(0),
    ).ok();

    // Link connections
    output.push_str("## Link Connections\n");
    if let Some(ref pid_a) = page_a_id {
        let a_links_b: bool = conn.query_row(
            "SELECT COUNT(*) FROM link_edges WHERE source_page_id = ?1 AND target_url = ?2",
            rusqlite::params![pid_a, url_b],
            |row| row.get::<_, i64>(0),
        ).unwrap_or(0) > 0;
        if a_links_b { output.push_str("  A links to B\n"); }
    }
    if let Some(ref pid_b) = page_b_id {
        let b_links_a: bool = conn.query_row(
            "SELECT COUNT(*) FROM link_edges WHERE source_page_id = ?1 AND target_url = ?2",
            rusqlite::params![pid_b, url_a],
            |row| row.get::<_, i64>(0),
        ).unwrap_or(0) > 0;
        if b_links_a { output.push_str("  B links to A\n"); }
    }

    // Shared entities
    output.push_str("\n## Shared Entities\n");
    if let (Some(ref pid_a), Some(ref pid_b)) = (&page_a_id, &page_b_id) {
        let shared = crate::indexer::entity_extractor::get_shared_entities(conn, pid_a, pid_b)?;
        if shared.is_empty() {
            output.push_str("  No shared entities.\n");
        } else {
            for e in &shared {
                output.push_str(&format!("  - {} ({})\n", e.name, e.entity_type));
            }
        }
    }

    output.push('\n');
    Ok(vec![ToolContent::text(output)])
}

async fn tool_related_entities(&mut self, args: Option<Value>) -> Result<Vec<ToolContent>> {
    let engine = match self.get_engine().await {
        Some(e) => e,
        None => return Err(anyhow!("Search index not available.")),
    };

    let args = args.unwrap_or(json!({}));
    let query = args.get("query").and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing required parameter: query"))?;
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;

    let conn = engine.get_conn();
    let entities = crate::indexer::entity_extractor::search_entities(conn, query, limit)?;

    if entities.is_empty() {
        return Ok(vec![ToolContent::text(format!("No entities found matching: {}", query))]);
    }

    let mut output = format!("Entities matching '{}' ({} results):\n\n", query, entities.len());

    for entity in &entities {
        output.push_str(&format!("**{}** ({}) — {} pages\n", entity.name, entity.entity_type, entity.page_count));

        // Show top pages for this entity
        let pages = crate::indexer::entity_extractor::get_pages_for_entity(conn, entity.entity_id, 5)?;
        for page in &pages {
            output.push_str(&format!("  - {} [{}]\n", page.title, page.url));
        }
        output.push('\n');
    }

    Ok(vec![ToolContent::text(output)])
}
```

- [ ] **Step 4: Add get_conn method to IndexEngine**

In `src/indexer/engine.rs`, add:

```rust
/// Get a reference to the underlying database connection.
/// Used by graph queries that need direct DB access.
pub fn get_conn(&self) -> &Connection {
    self.fts.conn()
}
```

- [ ] **Step 5: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 6: Commit**

```bash
git add src/mcp/server.rs src/indexer/engine.rs
git commit -m "feat: add MCP tools for graph exploration, connections, and entity search"
```

---

## Task 11: HTTP Endpoints for Graph Queries

**Files:**
- Modify: `src/http/server.rs`

The HTTP server uses Axum with message-passing via `EngineHandle`. Graph queries need direct DB access, so we add new `EngineRequest` variants.

- [ ] **Step 1: Add EngineRequest variants for graph queries**

In `src/http/server.rs`, add to the `EngineRequest` enum:

```rust
GraphExplore {
    url: String,
    depth: usize,
    layer: String,
    reply: oneshot::Sender<anyhow::Result<String>>,
},
FindConnections {
    url_a: String,
    url_b: String,
    reply: oneshot::Sender<anyhow::Result<String>>,
},
RelatedEntities {
    query: String,
    limit: usize,
    reply: oneshot::Sender<anyhow::Result<String>>,
},
```

- [ ] **Step 2: Handle the new requests in the engine task**

In the `spawn` method's `while let Some(req)` loop, add match arms that call the same graph functions used by the MCP tools (from `crate::indexer::graph` and `crate::indexer::entity_extractor`). Format results as JSON strings via serde_json.

- [ ] **Step 3: Add EngineHandle methods**

```rust
pub async fn graph_explore(&self, url: String, depth: usize, layer: String) -> anyhow::Result<String> {
    let (reply, rx) = oneshot::channel();
    self.tx.send(EngineRequest::GraphExplore { url, depth, layer, reply }).await
        .map_err(|_| anyhow::anyhow!("Engine task is gone"))?;
    rx.await.map_err(|_| anyhow::anyhow!("Engine task dropped reply"))?
}

pub async fn find_connections(&self, url_a: String, url_b: String) -> anyhow::Result<String> {
    let (reply, rx) = oneshot::channel();
    self.tx.send(EngineRequest::FindConnections { url_a, url_b, reply }).await
        .map_err(|_| anyhow::anyhow!("Engine task is gone"))?;
    rx.await.map_err(|_| anyhow::anyhow!("Engine task dropped reply"))?
}

pub async fn related_entities(&self, query: String, limit: usize) -> anyhow::Result<String> {
    let (reply, rx) = oneshot::channel();
    self.tx.send(EngineRequest::RelatedEntities { query, limit, reply }).await
        .map_err(|_| anyhow::anyhow!("Engine task is gone"))?;
    rx.await.map_err(|_| anyhow::anyhow!("Engine task dropped reply"))?
}
```

- [ ] **Step 4: Add routes and handlers**

Add routes to the Router:

```rust
.route("/api/graph/explore", post(handle_graph_explore))
.route("/api/graph/connections", post(handle_graph_connections))
.route("/api/graph/entities", post(handle_graph_entities))
```

Add request types:

```rust
#[derive(Debug, Deserialize)]
struct GraphExploreRequest {
    url: String,
    #[serde(default = "default_graph_depth")]
    depth: usize,
    #[serde(default = "default_graph_layer")]
    layer: String,
}

fn default_graph_depth() -> usize { 1 }
fn default_graph_layer() -> String { "all".to_string() }

#[derive(Debug, Deserialize)]
struct FindConnectionsRequest {
    url_a: String,
    url_b: String,
}

#[derive(Debug, Deserialize)]
struct RelatedEntitiesRequest {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
}
```

Add handler functions that call the EngineHandle methods and return the JSON result.

- [ ] **Step 5: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 6: Commit**

```bash
git add src/http/server.rs
git commit -m "feat: add HTTP endpoints for graph explore, connections, and entity search"
```

---

## Task 12: Export/Import Graph Data

> **Note:** Task numbering was adjusted after inserting HTTP endpoints as Task 11.

**Files:**
- Modify: `src/indexer/export.rs`
- Modify: `src/indexer/import.rs`

- [ ] **Step 1: Add graph tables to export schema**

In `src/indexer/export.rs`, in `create_export_schema`, add after the `export.chunks` table creation and before the metadata table:

```sql
CREATE TABLE IF NOT EXISTS export.link_edges (
    source_page_id TEXT NOT NULL,
    target_url TEXT NOT NULL,
    anchor_text TEXT,
    UNIQUE(source_page_id, target_url)
);
CREATE INDEX IF NOT EXISTS export.idx_link_target ON link_edges(target_url);

CREATE TABLE IF NOT EXISTS export.entities (
    entity_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    canonical_name TEXT NOT NULL,
    UNIQUE(canonical_name, entity_type)
);

CREATE TABLE IF NOT EXISTS export.page_entities (
    page_id TEXT NOT NULL,
    entity_id INTEGER NOT NULL,
    mention_count INTEGER DEFAULT 1,
    source TEXT NOT NULL,
    confidence REAL DEFAULT 1.0,
    PRIMARY KEY (page_id, entity_id)
);
```

Update the `schema_version` in the export to 4:

```sql
INSERT INTO export.schema_version (version) VALUES (4);
```

- [ ] **Step 2: Copy graph data during export**

In `export_index`, after copying chunks and vectors, add:

```rust
// Copy link edges for exported pages
let link_query = format!(
    "INSERT INTO export.link_edges SELECT le.* FROM main.link_edges le JOIN main.pages p ON p.page_id = le.source_page_id WHERE {}",
    domain_conditions.iter().map(|c| c.replace("url", "p.url")).collect::<Vec<_>>().join(" OR ")
);
let links_count = execute_with_domain_params(&conn, &link_query, &domain_patterns)?;
info!("Exported {} link edges", links_count);

// Copy entities referenced by exported pages
conn.execute_batch(
    r#"INSERT OR IGNORE INTO export.entities
       SELECT DISTINCT e.* FROM main.entities e
       JOIN main.page_entities pe ON pe.entity_id = e.entity_id
       JOIN export.pages p ON p.page_id = pe.page_id"#,
)?;

conn.execute_batch(
    r#"INSERT OR IGNORE INTO export.page_entities
       SELECT pe.* FROM main.page_entities pe
       JOIN export.pages p ON p.page_id = pe.page_id"#,
)?;
```

- [ ] **Step 3: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 4: Commit**

```bash
git add src/indexer/export.rs src/indexer/import.rs
git commit -m "feat: include graph tables (link_edges, entities) in export/import"
```

---

## Task 13: Add Similarity Build and Reinforcement to CLI Pipeline

**Files:**
- Modify: `src/indexer/engine.rs`

- [ ] **Step 1: Add build_similarity_graph call after index_all**

Add a public method to `IndexEngine`:

```rust
/// Build the similarity graph from existing chunk embeddings.
pub fn build_similarity_graph(&self) -> Result<usize> {
    crate::indexer::graph::build_similarity_graph(self.fts.conn(), 10)
}

/// Reinforce similarity edges based on search results.
pub fn reinforce_search_results(&self, result_urls: &[String]) -> Result<usize> {
    crate::indexer::graph::reinforce_search_results(self.fts.conn(), result_urls, 0.01)
}

/// Compute PageRank over the link graph.
pub fn compute_pagerank(&self) -> Result<usize> {
    crate::indexer::graph::compute_pagerank(self.fts.conn(), 0.85, 100)
}

/// Apply memory decay to similarity boosts.
pub fn decay_similarity_boosts(&self) -> Result<usize> {
    crate::indexer::graph::decay_interaction_boosts(self.fts.conn(), 0.95)
}
```

- [ ] **Step 2: Add post-search reinforcement**

In the `search` method of `IndexEngine`, after getting results, reinforce:

```rust
pub async fn search(
    &self,
    query: &str,
    limit: usize,
    mode: SearchMode,
) -> Result<Vec<HybridSearchResult>> {
    let vec_store = self.vec_store()?;
    let searcher = HybridSearcher::new(&self.ollama, &vec_store, &self.fts)
        .with_graph_config(self.config.graph.clone());
    let results = searcher.search(query, limit, mode).await?;

    // Asynchronous reinforcement — don't block on it
    let result_urls: Vec<String> = results.iter().map(|r| r.url.clone()).collect();
    if result_urls.len() >= 2 {
        if let Err(e) = self.reinforce_search_results(&result_urls) {
            tracing::debug!("Similarity reinforcement failed: {}", e);
        }
    }

    Ok(results)
}
```

- [ ] **Step 3: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 4: Commit**

```bash
git add src/indexer/engine.rs
git commit -m "feat: add similarity graph build, post-search reinforcement, and PageRank to engine"
```

---

## Task 14: Wire Graph Build into Main CLI

**Files:**
- Modify: `src/main.rs`

- [ ] **Step 1: Read main.rs to understand the CLI structure**

Read: `src/main.rs`

- [ ] **Step 2: Add graph build step after indexing**

After the `index` subcommand's `index_all` call, add:

```rust
info!("Building graph layers...");

// Compute PageRank
match engine.compute_pagerank() {
    Ok(n) => info!("PageRank computed for {} pages", n),
    Err(e) => warn!("PageRank computation failed: {}", e),
}

// Build similarity graph
match engine.build_similarity_graph() {
    Ok(n) => info!("Similarity graph: {} edges created", n),
    Err(e) => warn!("Similarity graph build failed: {}", e),
}
```

- [ ] **Step 3: Verify it compiles**

Run: `cargo check`
Expected: No errors.

- [ ] **Step 4: Commit**

```bash
git add src/main.rs
git commit -m "feat: build graph layers (PageRank, similarity) after indexing"
```

---

## Task 15: End-to-End Verification

- [ ] **Step 1: Run full test suite**

Run: `cargo test`
Expected: All tests pass.

- [ ] **Step 2: Run clippy**

Run: `cargo clippy -- -D warnings`
Expected: No warnings.

- [ ] **Step 3: Verify build**

Run: `cargo build`
Expected: Clean build.

- [ ] **Step 4: Final commit if any fixes were needed**

```bash
git add -A
git commit -m "fix: address test and clippy issues from graph memory layers"
```

---

## Deferred to Follow-Up

- **Entity LLM enrichment** (spec build step 3): Optional Ollama NER for high-quality pages. Ship heuristic-only first, add LLM enrichment once the entity schema and queries are proven useful.
- **Cluster cohesion in RRF**: The `cohesion_weight` config is defined but the similarity-based cluster cohesion score is not yet wired into `compute_graph_scores` — this requires the similarity graph to be populated first and adds query-time complexity. Add once similarity graph is validated.

## Verification Summary

1. **Unit tests**: Schema migration, link edge CRUD, PageRank convergence, entity extraction/canonicalization, similarity edge construction/decay
2. **Integration**: `cargo test` — all modules work together
3. **Manual smoke test**: After indexing real data, run `rhizome search "topic"` and check debug logs for graph_rank
4. **MCP tools**: Start MCP server and call `graph_explore`, `find_connections`, `related_entities`
5. **Export round-trip**: Export with `rhizome export`, verify graph tables present in output DB
