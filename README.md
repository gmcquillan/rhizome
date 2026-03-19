# Rhizome

A self-hosted web crawler and search engine with hybrid search and AI assistant integration.

Rhizome crawls websites, indexes content using both keyword and semantic search, and exposes results through a CLI and an [MCP](https://modelcontextprotocol.io/) server that AI assistants like Claude can use directly.

## Features

- **Web crawling** with URL frontier, robots.txt respect, rate limiting, and domain scoping
- **Hybrid search** combining BM25 keyword search with vector similarity (Reciprocal Rank Fusion)
- **MCP server** for integration with Claude Desktop and other AI assistants
- **Configurable** via environment variables or TOML, with sensible defaults
- **Self-contained** — your data stays on your machine

## Architecture

```
crawl → index → search
                  ↕
              MCP server → AI assistants
```

| Component | What it does | Backing store |
|-----------|-------------|---------------|
| Crawler   | Fetches pages, respects robots.txt, manages URL frontier | SQLite + JSON files |
| Indexer   | Chunks text, generates embeddings, builds FTS index | Ollama + Qdrant + SQLite |
| Search    | Hybrid retrieval with reciprocal rank fusion | Qdrant + SQLite |
| MCP Server | Exposes search as tools over JSON-RPC (stdio) | — |

### Dependencies

Rhizome requires two external services for indexing and semantic search:

- [**Qdrant**](https://qdrant.tech/) — vector database for semantic search
- [**Ollama**](https://ollama.ai/) — local embedding generation (uses `nomic-embed-text` by default)

The crawler and keyword-only search work without these services.

## Quick Start (Docker)

The easiest way to run the full stack:

```bash
git clone https://github.com/gmcquillan/rhizome.git
cd rhizome
docker compose up -d
```

This starts Rhizome, Qdrant, and Ollama. Then pull the embedding model and start crawling:

```bash
# Pull the embedding model (first time only)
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
- [Qdrant](https://qdrant.tech/documentation/quick-start/) running on `localhost:6334` (gRPC port)
- [Ollama](https://ollama.ai/) running on `localhost:11434` with `nomic-embed-text` pulled

### Build and run

```bash
cargo build --release

# Crawl and index in one step
./target/release/rhizome sync https://example.com

# Or crawl and index separately
./target/release/rhizome crawl https://example.com --depth 3 -j 8
./target/release/rhizome index

# Search
./target/release/rhizome search "your query"

# Manage your corpus
./target/release/rhizome list --verbose
./target/release/rhizome delete "https://example.com/old-page"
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
