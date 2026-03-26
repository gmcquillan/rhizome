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
| `--profile <PROFILE>` | — | Use a seed profile instead of inline URLs |
| `-d, --depth <N>` | 3 | Maximum crawl depth from seed URLs |
| `-r, --rate-limit <N>` | 1.5 | Requests per second |
| `-s, --scope <SCOPE>` | same-domain | `same-host`, `same-domain`, or `any` |
| `-u, --user-agent <UA>` | Googlebot | Custom User-Agent string |
| `--ignore-noindex` | false | Ignore robots noindex meta tags |
| `-j, --concurrency <N>` | 4 | Maximum concurrent requests |
| `-v, --verbose` | false | Debug logging |

### `rhizome seed`

Manage seed profiles for repeatable crawls.

#### `rhizome seed add <PROFILE> <URLS...>`

Add seed URLs to a profile (creates the profile if it doesn't exist).

#### `rhizome seed remove <PROFILE> <URLS...>`

Remove seed URLs from a profile.

#### `rhizome seed list [PROFILE]`

List all profiles, or show seeds in a specific profile.

#### `rhizome seed delete-profile <PROFILE>`

Delete a profile and all its seeds.

#### `rhizome seed config <PROFILE>`

Show or update per-profile crawl settings.

| Flag | Description |
|------|-------------|
| `--depth <N>` | Maximum crawl depth |
| `--scope <SCOPE>` | Domain scope (`same-host`, `same-domain`, `any`) |
| `--rate-limit <N>` | Requests per second |
| `--concurrency <N>` | Maximum concurrent requests |

### `rhizome index`

Process crawled pages into a searchable index. Requires Ollama for semantic search.

| Flag | Default | Description |
|------|---------|-------------|
| `--full` | false | Embed all pages (skip triage, disable quality gate) |
| `-v, --verbose` | false | Debug logging |

### `rhizome search <QUERY>`

Query the index.

| Flag | Default | Description |
|------|---------|-------------|
| `-l, --limit <N>` | 10 | Number of results |
| `-m, --mode <MODE>` | hybrid | `hybrid`, `semantic`, or `keyword` |
| `--promote <PROFILE>` | — | Promote result URLs to a seed profile |
| `--include <REMOTES...>` | — | Include named remote indexes in search |
| `--include-all` | false | Include all imported remote indexes |
| `-v, --verbose` | false | Debug logging |

### `rhizome serve`

Run the MCP server for AI assistant integration.

| Flag | Default | Description |
|------|---------|-------------|
| `--http` | false | Also start HTTP search endpoint for peer queries |
| `--port <PORT>` | 7890 | HTTP port (from config if not specified) |
| `-v, --verbose` | false | Debug logging (to stderr) |

### `rhizome export`

Export a subset of the index to a portable file for sharing.

| Flag | Default | Description |
|------|---------|-------------|
| `--profile <PROFILE>` | — | Export pages matching a seed profile's domains |
| `--domain <DOMAINS...>` | — | Export pages matching these domains |
| `-o, --output <PATH>` | — | Output file path |
| `--node-name <NAME>` | *(empty)* | Node name to embed in export metadata |

### `rhizome import <PATH>`

Import a remote index for cross-index search.

| Flag | Description |
|------|-------------|
| `-n, --name <NAME>` | Name for this remote index (required) |

### `rhizome remotes`

Manage imported remote indexes.

#### `rhizome remotes list`

List all imported remote indexes.

#### `rhizome remotes remove <NAME>`

Remove an imported remote index.

### `rhizome peers`

Manage peer nodes for cooperative search.

#### `rhizome peers list`

List configured peers.

#### `rhizome peers add <NAME> <URL>`

Add a peer node (e.g., `rhizome peers add alice http://alice.local:7890`).

#### `rhizome peers remove <NAME>`

Remove a peer node.

### `rhizome sync <URL>`

Crawl and index a single URL in one step.

| Flag | Default | Description |
|------|---------|-------------|
| `-d, --depth <N>` | 2 | Maximum crawl depth |
| `-v, --verbose` | false | Debug logging |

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

Remove everything — crawl data, index, vectors, and raw storage. Start completely fresh.

#### `rhizome reset domain <DOMAIN>`

Remove all pages matching a domain from the crawl database, FTS index, and vector index.

```bash
rhizome reset domain example.com
```

#### `rhizome reset index`

Remove all indexed data (FTS and vectors) but keep crawl data and raw storage. Re-index with `rhizome index`.

### `rhizome eval` *(developer)*

Evaluate search quality against a golden set.

| Flag | Default | Description |
|------|---------|-------------|
| `--save-baseline` | false | Save current scores as baseline |
| `--queries <PATH>` | eval/queries.txt | Path to queries file |
| `--qrels <PATH>` | eval/qrels.txt | Path to relevance judgments file |
| `--baseline <PATH>` | eval/baseline.json | Path to baseline file |
| `-v, --verbose` | false | Show full ranked lists per query |

### `rhizome eval-triage` *(developer)*

Evaluate triage classification accuracy against a golden set.

| Flag | Default | Description |
|------|---------|-------------|
| `--save-baseline` | false | Save current scores as baseline |
| `--golden-set <PATH>` | eval/triage_golden.txt | Path to golden set file |
| `--baseline <PATH>` | eval/triage_baseline.json | Path to baseline file |
| `-v, --verbose` | false | Show per-example results |

## Cooperative Search

Rhizome is designed for small-scale cooperative use — you crawl your corner of the web, friends crawl theirs, and you share what you find.

### Offline Sharing

Export a subset of your index and share the file:

```bash
# Export pages matching a seed profile's domains
rhizome export --profile myseeds -o my-index.rhizome

# Share the file with a friend, then they import it
rhizome import my-index.rhizome --name alice

# Search across your index and Alice's
rhizome search --include alice "query"
```

### Live Peers

For real-time federated search, connect to friends running the HTTP API:

```bash
# Add a peer
rhizome peers add alice http://alice.local:7890

# Search your index and all peers
rhizome search --include-all "distributed systems"
```

Peers require `rhizome serve --http` running on both sides.

### HTTP API

The HTTP server (`rhizome serve --http`) exposes these endpoints:

| Endpoint | Method | Description |
|----------|--------|-------------|
| `/api/search` | POST | Search the index (JSON body: `query`, `limit`, `mode`) |
| `/api/stats` | GET | Index statistics |
| `/api/seed` | POST | Add a URL to a seed profile (JSON body: `url`, `profile`) |
| `/api/seed/add` | GET | Add seed via query params (used by bookmarklet) |
| `/api/seed/bookmarklet` | GET | Returns bookmarklet JavaScript |
| `/api/health` | GET | Health check |

## Deployment

### Docker (recommended)

Copy the systemd unit and edit the working directory to point at your rhizome clone:

```bash
sudo cp rhizome.service /etc/systemd/system/

# Edit WorkingDirectory= to point at your rhizome clone
sudo sed -i 's|/opt/rhizome|/path/to/your/rhizome|' /etc/systemd/system/rhizome.service

sudo systemctl daemon-reload
sudo systemctl enable --now rhizome
```

Check status and logs:

```bash
sudo systemctl status rhizome
journalctl -u rhizome -f
```

### Native Binary

For users who built from source, a hardened user-level unit is provided:

```bash
mkdir -p ~/.config/systemd/user
cp rhizome-native.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now rhizome-native
```

Check logs:

```bash
journalctl --user -u rhizome-native -f
```

To keep the service running after logout (headless servers):

```bash
loginctl enable-linger $USER
```

## MCP Integration

To use Rhizome as a search tool in Claude Desktop or other MCP clients, add it to your MCP configuration:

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

The MCP server exposes three tools:

- **`search`** — hybrid search across indexed content (params: `query`, `limit`, `mode`)
- **`get_stats`** — index statistics (page count, vector count, content size)
- **`add_seed`** — add a URL to a seed profile for future crawling (params: `url`, `profile`)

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
| `RHIZOME_EMBEDDING_MODEL` | `nomic-embed-text` | Embedding model name |
| `RHIZOME_TRIAGE_MODEL` | `qwen2:1.5b` | Triage classification model |
| `RHIZOME_MIN_QUALITY_FOR_EMBEDDING` | `0.5` | Minimum quality score for embedding |
| `RHIZOME_MIN_CONTENT_LENGTH_FOR_EMBEDDING` | `500` | Minimum content length for embedding |
| `RHIZOME_ENABLE_TRIAGE` | `false` | Enable AI quality triage |
| `RHIZOME_MAX_CHUNKS_PER_PAGE` | `50` | Maximum chunks per page |
| `RHIZOME_BM25_WEIGHT_URL` | `1.0` | BM25 URL field weight |
| `RHIZOME_BM25_WEIGHT_TITLE` | `5.0` | BM25 title field weight |
| `RHIZOME_BM25_WEIGHT_DESCRIPTION` | `2.0` | BM25 description field weight |
| `RHIZOME_BM25_WEIGHT_CONTENT` | `1.0` | BM25 content field weight |
| `RHIZOME_TRANSPORT` | `stdio` | MCP transport mode |
| `RHIZOME_HTTP_PORT` | `7890` | HTTP server port |
| `RHIZOME_NODE_NAME` | *(empty)* | Node name for exports and peer identification |

### Config File

Rhizome reads `$XDG_CONFIG_HOME/rhizome/config.toml` (typically `~/.config/rhizome/config.toml`) if it exists. Environment variables override any values set in the file.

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

[server]
transport = "stdio"
http_port = 7890
node_name = "mynode"

[[server.peers]]
name = "alice"
url = "http://alice.local:7890"
```

## License

MIT
