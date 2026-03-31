# Graph Memory Layers for Rhizome

## Context

Rhizome currently searches crawled web content via hybrid BM25 + vector search with RRF fusion. Pages are indexed independently — there are no explicit relationships between them beyond SimHash near-duplicate detection. The crawler already extracts hyperlinks and the indexer already computes embeddings, but this structural and semantic information is discarded after its immediate use.

Adding graph memory layers will let Rhizome capture and exploit three kinds of relationships between pages: hyperlink structure, shared entities, and embedding-based similarity. These layers improve search ranking, enable new traversal-style queries ("what links here?", "what connects A and B?"), and create an associative memory that strengthens connections based on search behavior.

## Architecture Overview

Three graph layers stored in SQLite (`index.db`), added as schema migration v4:

```
┌─────────────────────────────────────────────────┐
│                  Search Query                    │
├────────────┬──────────────┬─────────────────────┤
│  BM25/FTS  │  Vector/Sem  │   Graph Signals     │
│  (existing) │  (existing)  │   (new)             │
├────────────┴──────────────┴─────────────────────┤
│         Reciprocal Rank Fusion (RRF)            │
│    + graph_authority + entity_relevance          │
│    + cluster_cohesion                            │
├─────────────────────────────────────────────────┤
│                 index.db                         │
│  ┌───────────┐ ┌──────────┐ ┌────────────────┐  │
│  │ link_edges│ │ entities │ │similarity_edges│  │
│  │           │ │ page_ent │ │                │  │
│  └───────────┘ └──────────┘ └────────────────┘  │
└─────────────────────────────────────────────────┘
```

## Layer 1: Link Graph

### Purpose

Capture the hyperlink structure between crawled pages. The link extractor (`src/crawler/link_extractor.rs`) already parses every `<a>` tag — this layer persists those edges instead of discarding them.

### Schema

```sql
CREATE TABLE link_edges (
    source_page_id TEXT NOT NULL,
    target_url TEXT NOT NULL,
    anchor_text TEXT,
    UNIQUE(source_page_id, target_url)
);
CREATE INDEX idx_link_target ON link_edges(target_url);
```

### Population

During indexing (in `IndexEngine::index_page`), after text extraction, store each outbound link from the page. Both internal and external links are stored — internal links form the traversable graph, external links contribute to authority signals.

### PageRank Computation

A periodic maintenance task computes PageRank over the internal link graph and stores the result as `graph_authority REAL` on the `pages` table. Recomputed after each crawl cycle completes, not on every page index.

Algorithm: iterative PageRank with damping factor 0.85, converging when max delta < 0.001 or after 100 iterations. Only internal links (target_url matches a known page) participate.

Note: at personal scale (hundreds to low thousands of pages), PageRank may not produce meaningful authority differentiation — the graph is sparse and domain-clustered. Simple in-degree (count of inbound links, optionally weighted by source domain diversity) is the fallback if PageRank proves uninformative empirically. Both values are cheap to compute and store.

### Query Capabilities

- Backlinks: pages that link to a given URL
- Outlinks: pages a given URL links to
- Authority ranking: pages sorted by graph_authority

## Layer 2: Entity Graph

### Purpose

Extract named entities from page content and store relationships between pages sharing entities. Creates semantic bridges between pages that may never link to each other.

### Schema

```sql
CREATE TABLE entities (
    entity_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    entity_type TEXT NOT NULL,  -- 'person', 'org', 'concept', 'technology', 'place'
    canonical_name TEXT NOT NULL,
    UNIQUE(canonical_name, entity_type)
);

CREATE TABLE page_entities (
    page_id TEXT NOT NULL,
    entity_id INTEGER NOT NULL REFERENCES entities(entity_id),
    mention_count INTEGER DEFAULT 1,
    source TEXT NOT NULL,       -- 'heuristic' or 'llm'
    confidence REAL DEFAULT 1.0,
    PRIMARY KEY (page_id, entity_id)
);
CREATE INDEX idx_entity_pages ON page_entities(entity_id);
```

### Extraction: Hybrid Approach

**Heuristic pass (always runs)**:
- Extract from `<h1>`–`<h3>` headings, `<strong>`/`<b>` text, link anchor text, page title, meta description
- Capitalization-based NER: sequences of capitalized words that aren't sentence-initial
- Known entity type markers (e.g., "Inc.", "Corp.", "University" → org; language/framework names → technology)
- Source field: `"heuristic"`, confidence: `0.7`

**LLM pass (optional, high-quality pages)**:
- Only for pages with `quality_score > 0.6` and when Ollama is available
- Structured extraction prompt asking for entities with type and confidence
- Source field: `"llm"`, confidence: as returned by model
- Graceful degradation: if Ollama is unavailable, heuristic-only results stand

### Canonicalization

`canonical_name` = lowercase + whitespace normalization. "Mozilla Foundation" and "mozilla foundation" collapse to one entity row. On conflict, the higher-confidence source wins for the display `name`.

### Query Capabilities

- Entities on a page
- Pages mentioning a given entity
- Shared entities between two pages (entity bridge)
- Entity centrality: entities appearing on many high-authority pages

## Layer 3: Similarity Graph (Associative Memory)

### Purpose

Build a nearest-neighbor graph over existing chunk embeddings, with edges that strengthen based on search co-occurrence. The graph learns from usage — pages you frequently find together become more strongly associated.

### Schema

```sql
CREATE TABLE similarity_edges (
    chunk_a INTEGER NOT NULL REFERENCES chunks(rowid),
    chunk_b INTEGER NOT NULL REFERENCES chunks(rowid),
    base_score REAL NOT NULL,         -- cosine similarity from embeddings
    interaction_boost REAL DEFAULT 0.0, -- accumulated from search co-occurrence
    combined_score REAL GENERATED ALWAYS AS (base_score + interaction_boost) STORED,
    created_at TEXT DEFAULT (datetime('now')),
    last_reinforced TEXT,
    PRIMARY KEY (chunk_a, chunk_b),
    CHECK (chunk_a < chunk_b)         -- canonical ordering, no duplicate pairs
);
CREATE INDEX idx_sim_chunk_a ON similarity_edges(chunk_a);
CREATE INDEX idx_sim_chunk_b ON similarity_edges(chunk_b);
CREATE INDEX idx_sim_combined ON similarity_edges(combined_score DESC);
```

### Population

**Batch construction** (after indexing):
- For each chunk, find k=10 nearest neighbors using existing sqlite-vec embeddings
- Store as edges with `base_score` = cosine similarity
- Edge budget: max 10 edges per chunk. With 50k chunks → ~500k edges, a few MB in SQLite.

**Reinforcement on search**:
- After a search returns results, for each pair of result URLs in the top-N, find their chunks' similarity edges and increment `interaction_boost` by a small delta (0.01)
- Update `last_reinforced` timestamp
- This happens asynchronously after returning results to the user

### Memory Decay

A scheduled maintenance task (weekly) multiplies all `interaction_boost` values by 0.95. Edges where `interaction_boost` has decayed below 0.001 get their boost zeroed. This prevents stale associations from dominating.

### Query Capabilities

- "Pages similar to this one" — k-NN traversal via similarity edges, ranked by combined_score
- "Show me the neighborhood" — 2-hop traversal for exploring topic clusters
- Association strength reflects both content similarity AND search behavior

## Search Integration

### Graph Score Computation

Three graph signals combine into a graph score per URL:

```
graph_score(url) = w1 * graph_authority(url)
                 + w2 * entity_relevance(url, query)
                 + w3 * cluster_cohesion(url, result_set)
```

Where:
- `graph_authority`: normalized PageRank from link graph (0.0–1.0)
- `entity_relevance`: 1.0 if the query matches a known entity mentioned on the page, 0.0 otherwise, scaled by mention_count
- `cluster_cohesion`: average combined_score of similarity edges between this URL's chunks and other result URLs' chunks

Weights `w1`, `w2`, `w3` configurable in `config.toml` under `[index.graph]`:

```toml
[index.graph]
enabled = true
authority_weight = 0.3
entity_weight = 0.3
cohesion_weight = 0.4
```

### RRF Fusion

The graph score produces a graph rank for each URL. This feeds into the existing RRF as a third rank source alongside vector rank and keyword rank:

```
rrf_score(url) = 1/(k + vector_rank) + 1/(k + keyword_rank) + 1/(k + graph_rank)
```

Graph ranking is optional — if `[index.graph].enabled = false` or graph tables are empty, search falls back to the existing two-source RRF.

## API: MCP Tools

Three new tools exposed via the MCP server:

### `graph_explore`
- **Params**: `url` (string), `depth` (int, default 1, max 3), `layer` ("links" | "entities" | "similar" | "all")
- **Returns**: List of connected pages with edge type, score, and metadata
- **Use case**: "Show me what's connected to this page"

### `find_connections`
- **Params**: `url_a` (string), `url_b` (string)
- **Returns**: Paths between the two pages across all graph layers (link paths, shared entities, similarity chains)
- **Use case**: "How are these two pages related?"

### `related_entities`
- **Params**: `query` (string), `limit` (int, default 10)
- **Returns**: Matching entities with their types, page counts, and top associated pages
- **Use case**: "What does the index know about [topic]?"

## API: HTTP Endpoints

Mirror the MCP tools for peer access:

- `POST /api/graph/explore` — body: `{url, depth, layer}`
- `POST /api/graph/connections` — body: `{url_a, url_b}`
- `POST /api/graph/entities` — body: `{query, limit}`

## Export/Import

Graph tables are included in exported `.db` files (`src/indexer/export.rs`). When importing a remote index, link_edges, entities, page_entities, and similarity_edges from the remote are available for cross-index graph queries.

Entity canonicalization ensures entities from different indexes merge cleanly. Link edges referencing cross-index URLs create bridges between local and remote knowledge.

## Build Order

1. **Link graph** — schema + population during indexing + backlink/outlink queries
2. **Entity graph** — schema + heuristic extraction + entity queries
3. **Entity graph LLM enrichment** — optional Ollama NER for high-quality pages
4. **Similarity graph** — schema + batch k-NN construction + traversal queries
5. **Similarity reinforcement** — search co-occurrence tracking + decay
6. **RRF integration** — PageRank computation + graph score in fusion
7. **MCP tools** — graph_explore, find_connections, related_entities
8. **HTTP endpoints** — mirror MCP tools
9. **Export/import** — include graph data in portable indexes

## Key Files to Modify

- `src/indexer/fts.rs` — schema migration v4 (add graph tables, graph_authority column)
- `src/indexer/engine.rs` — populate link_edges and page_entities during indexing
- `src/indexer/search.rs` — graph score computation and RRF integration
- `src/crawler/link_extractor.rs` — return structured link data (anchor text) not just URLs
- `src/indexer/text_extractor.rs` — heuristic entity extraction
- `src/indexer/mod.rs` — new modules for graph operations
- `src/mcp/server.rs` — new MCP tools
- `src/config.rs` — graph configuration
- `src/indexer/export.rs` — include graph tables in exports
- `src/indexer/import.rs` — import graph data from remotes

## New Files

- `src/indexer/graph.rs` — graph storage, PageRank computation, traversal queries, similarity batch construction, reinforcement logic
- `src/indexer/entity_extractor.rs` — heuristic + LLM entity extraction

## Verification

1. **Unit tests**: Graph storage CRUD, PageRank convergence on a small test graph, entity canonicalization, similarity edge construction
2. **Integration test**: Crawl a small set of interlinked pages → index → verify link_edges populated → verify entity extraction → verify similarity edges → run graph_explore via MCP
3. **Search quality**: Compare hybrid search results with and without graph signals on existing eval set
4. **Manual smoke test**: `rhizome search "rust programming"` with graph enabled, verify graph_rank appears in debug output
5. **Export round-trip**: Export index with graph data → import → verify graph queries work on imported data
