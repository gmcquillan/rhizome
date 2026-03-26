# Rhizome

A self-hosted web crawler and search engine built for small-scale cooperative use. Crawl your corner of the web, index it with hybrid search, and share indexes with friends.

## Features

- **Fully self-contained** — everything stored in SQLite, no external databases required
- **Hybrid search** combining BM25 keyword search with vector similarity (Reciprocal Rank Fusion)
- **Cooperative search** — export/import indexes to share with friends, or query peers live
- **Seed profiles** for repeatable, scheduled crawls
- **HTTP API** with a bookmarklet for adding seeds from the browser
- **MCP server** for integration with Claude and other AI assistants
- **Zero-dependency keyword search** — Ollama needed only for semantic/hybrid mode

## Architecture

```
crawl → index → search
                  ↕
           MCP server → AI assistants
           HTTP server → peers / browser
```

| Component | What it does | Backing store |
|-----------|-------------|---------------|
| Crawler   | Fetches pages, respects robots.txt, manages URL frontier | SQLite (crawl.db) + raw JSON |
| Indexer   | Chunks text, generates embeddings, builds FTS + vector index | SQLite (index.db) |
| Search    | Hybrid retrieval with reciprocal rank fusion | SQLite (index.db) |
| MCP Server | Exposes search + seed management over JSON-RPC (stdio) | — |
| HTTP Server | REST API for peer queries, federated search, and seed management | — |

### Dependencies

Rhizome's only external dependency is [**Ollama**](https://ollama.ai/) for generating embeddings (uses `nomic-embed-text` by default). Ollama is **optional** — keyword-only search works with zero external dependencies.

## Quick Start (Docker)

The easiest way to run the full stack:

```bash
git clone https://github.com/gmcquillan/rhizome.git
cd rhizome
docker compose up -d
```

This starts Rhizome (with HTTP API on port 7890) and Ollama. Then pull the embedding model and start crawling:

```bash
# Pull the embedding model (optional — keyword search works without it)
docker compose exec ollama ollama pull nomic-embed-text

# Crawl and index in one step
docker compose run rhizome sync https://example.com --depth 2

# Search
docker compose run rhizome search "your query"

# See what's indexed
docker compose run rhizome list --verbose
```

Or crawl and index separately for more control:

```bash
docker compose run rhizome crawl https://example.com --depth 3 -j 8
docker compose run rhizome index
```

## Quick Start (From Source)

### Prerequisites

- [Rust](https://rustup.rs/) (1.75+)
- [Ollama](https://ollama.ai/) (optional — needed for semantic/hybrid search)

### Build and install

```bash
cargo install --path .

# Crawl and index in one step
rhizome sync https://example.com

# Or crawl and index separately
rhizome crawl https://example.com --depth 3 -j 8
rhizome index

# Search
rhizome search "your query"

# Manage your corpus
rhizome list --verbose
rhizome delete "https://example.com/old-page"
```

## CLI Reference

### `rhizome crawl <URLS...>`

Crawl one or more seed URLs.

| Flag | Default | Description |
|------|---------|-------------|
| `-d, --depth <N>` | 3 | Maximum crawl depth from seed URLs |
| `-r, --rate-limit <N>` | 1.5 | Requests per second |
| `-s, --scope <SCOPE>` | same-domain | `same-host`, `same-domain`, or `any` |
| `-u, --user-agent <UA>` | Googlebot | Custom User-Agent string |
| `--ignore-noindex` | false | Ignore robots noindex meta tags |
| `-j, --concurrency <N>` | 4 | Maximum concurrent requests |
| `-v, --verbose` | false | Debug logging |

### `rhizome index`

Process crawled pages into a searchable index. Requires Qdrant and Ollama.

| Flag | Default | Description |
|------|---------|-------------|
| `-v, --verbose` | false | Debug logging |

### `rhizome search <QUERY>`

Query the index.

| Flag | Default | Description |
|------|---------|-------------|
| `-l, --limit <N>` | 10 | Number of results |
| `-m, --mode <MODE>` | hybrid | `hybrid`, `semantic`, or `keyword` |
| `-v, --verbose` | false | Debug logging |

### `rhizome serve`

Start the MCP server (JSON-RPC over stdio).

| Flag | Default | Description |
|------|---------|-------------|
| `-v, --verbose` | false | Debug logging (to stderr) |

### `rhizome stats`

Show crawl and storage statistics.

### `rhizome list`

List all indexed URLs.

| Flag | Default | Description |
|------|---------|-------------|
| `-v, --verbose` | false | Show title, size, and update time |

### `rhizome delete <URL>`

Remove a URL from the search index (both FTS and vector).

### `rhizome reset <TARGET>`

Reset the corpus at different granularities.

#### `rhizome reset all`

Remove everything — crawl data, index database, vectors, and raw storage. Start completely fresh.

#### `rhizome reset domain <DOMAIN>`

Remove all pages matching a domain from the crawl database, FTS index, and vector index.

```bash
rhizome reset domain example.com
```

#### `rhizome reset index`

Remove all indexed data (FTS database and vectors) but keep crawl data and raw storage. Re-index with `rhizome index`.

### `rhizome sync <URL>`

Crawl and index a URL in one step.

| Flag | Default | Description |
|------|---------|-------------|
| `-d, --depth <N>` | 2 | Maximum crawl depth |
| `-v, --verbose` | false | Debug logging |

## Configuration

All settings can be configured via environment variables, a TOML config file, or both. Precedence: **environment variables > config file > defaults**.

### Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `RHIZOME_DATA_DIR` | `~/.local/share/rhizome` | Data storage directory |
| `RHIZOME_USER_AGENT` | Googlebot UA | Crawler User-Agent string |
| `RHIZOME_RATE_LIMIT` | `1.5` | Requests per second |
| `RHIZOME_MAX_DEPTH` | `3` | Maximum crawl depth |
| `RHIZOME_TIMEOUT_SECS` | `30` | HTTP request timeout |
| `RHIZOME_MAX_RETRIES` | `3` | Max retries per URL |
| `RHIZOME_MAX_CONCURRENT` | `4` | Maximum concurrent crawl requests |
| `RHIZOME_OLLAMA_URL` | `http://localhost:11434` | Ollama API endpoint |
| `RHIZOME_EMBEDDING_MODEL` | `nomic-embed-text` | Ollama embedding model |
| `RHIZOME_QDRANT_URL` | `http://localhost:6334` | Qdrant API endpoint |
| `RHIZOME_TRANSPORT` | `stdio` | MCP server transport |

### Config File

Rhizome also reads `$XDG_CONFIG_HOME/rhizome/config.toml` (typically `~/.config/rhizome/config.toml`) if it exists. Environment variables override any values set in the file.

```toml
[crawler]
user_agent = "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
rate_limit = 1.5
max_depth = 3
timeout_secs = 30
max_retries = 3
max_concurrent = 4

[index]
ollama_url = "http://localhost:11434"
embedding_model = "nomic-embed-text"
qdrant_url = "http://localhost:6334"

[server]
transport = "stdio"
```

## MCP Integration

To use Rhizome as a search tool in Claude Desktop, add it to your MCP configuration:

```json
{
  "mcpServers": {
    "rhizome": {
      "command": "rhizome",
      "args": ["serve"]
    }
  }
}
```

Or with Docker:

```json
{
  "mcpServers": {
    "rhizome": {
      "command": "docker",
      "args": ["compose", "-f", "/path/to/rhizome/docker-compose.yml", "run", "--rm", "-i", "rhizome", "serve"]
    }
  }
}
```

The MCP server exposes two tools:
- **`search`** — hybrid search across indexed content (query, limit, mode)
- **`get_stats`** — index statistics

## License

MIT
