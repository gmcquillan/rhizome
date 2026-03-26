# README Overhaul Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Update all documentation and deployment files to reflect rhizome's current state (no Qdrant, cooperative search, seeds, peers, HTTP API).

**Architecture:** Three independent deliverables — docker-compose.yml cleanup, systemd unit files, and README rewrite. The README is the bulk of the work and depends on docker-compose being updated first (so examples are accurate).

**Tech Stack:** Markdown, YAML (docker-compose), INI (systemd units)

**Spec:** `docs/superpowers/specs/2026-03-26-readme-overhaul-design.md`

---

### Task 1: Clean up docker-compose.yml

**Files:**
- Modify: `docker-compose.yml`

- [ ] **Step 1: Remove Qdrant service and references**

Replace the entire `docker-compose.yml` with:

```yaml
services:
  ollama:
    image: ollama/ollama:latest
    ports:
      - "11434:11434"
    volumes:
      - ollama-data:/root/.ollama

  rhizome:
    build: .
    image: ghcr.io/gmcquillan/rhizome:latest
    depends_on:
      - ollama
    ports:
      - "7890:7890"
    volumes:
      - rhizome-data:/data
    environment:
      RHIZOME_OLLAMA_URL: http://ollama:11434
      RHIZOME_DATA_DIR: /data
    stdin_open: true
    # Default: serve with HTTP API on port 7890.
    # Override for other commands:
    #   docker compose run rhizome crawl https://example.com
    #   docker compose run rhizome index
    #   docker compose run rhizome search "your query"
    #   docker compose run rhizome stats
    command: ["serve", "--http"]

volumes:
  ollama-data:
  rhizome-data:
```

Changes from current:
- Removed `qdrant` service, `qdrant-data` volume, `RHIZOME_QDRANT_URL` env var
- Updated `depends_on` to only `ollama`
- Added `ports: "7890:7890"` for HTTP API
- Added `command: ["serve", "--http"]` to expose the HTTP search endpoint by default

- [ ] **Step 2: Commit**

```bash
git add docker-compose.yml
git commit -m "Remove Qdrant from docker-compose, expose HTTP API on port 7890"
```

---

### Task 2: Update systemd unit files

**Files:**
- Rename: `rhizome.service` → `rhizome-native.service`
- Create: `rhizome.service` (Docker-based)

- [ ] **Step 1: Rename existing unit to rhizome-native.service**

```bash
git mv rhizome.service rhizome-native.service
```

- [ ] **Step 2: Create Docker-based rhizome.service**

Create `rhizome.service` with:

```ini
[Unit]
Description=Rhizome - Self-hosted web crawler and search engine
Documentation=https://github.com/gmcquillan/rhizome
After=network-online.target docker.service
Requires=docker.service

[Service]
Type=simple
# Edit this to point at your rhizome clone:
WorkingDirectory=/opt/rhizome
ExecStart=/usr/bin/docker compose up
ExecStop=/usr/bin/docker compose down
Restart=on-failure
RestartSec=10

[Install]
WantedBy=multi-user.target
```

- [ ] **Step 3: Commit**

```bash
git add rhizome.service rhizome-native.service
git commit -m "Add Docker-based systemd unit, preserve native unit as alternative"
```

---

### Task 3: Rewrite README.md — Header, Architecture, Quick Start

**Files:**
- Modify: `README.md`

This task covers sections 1–4 of the README. Write the full content for these sections in one pass.

- [ ] **Step 1: Write sections 1-4**

Replace everything from the top of README.md through the end of the "Quick Start (From Source)" section (lines 1–98) with the updated content. Preserve the rest of the file for now.

**Section 1 — Header & Features:**
- Updated tagline emphasizing self-hosted + cooperative
- Feature bullets: self-contained (SQLite only), cooperative search, seed profiles, HTTP API + bookmarklet, MCP server, keyword search with zero deps

**Section 2 — Architecture:**
- Updated table (no Qdrant): Crawler → SQLite (crawl.db) + raw JSON; Indexer → SQLite (index.db); Search → SQLite (index.db); MCP Server → —; HTTP Server → —
- ASCII diagram: `crawl → index → search ↔ MCP/HTTP → AI assistants / peers`
- Dependencies: only Ollama (optional, for semantic search)

**Section 3 — Quick Start (Docker):**
- `git clone`, `docker compose up -d`
- `docker compose exec ollama ollama pull nomic-embed-text` (note: optional, keyword search works without)
- `docker compose run rhizome sync https://example.com --depth 2`
- `docker compose run rhizome search "your query"`
- Separate crawl + index example

**Section 4 — Quick Start (From Source):**
- Prerequisites: Rust 1.75+, Ollama (optional)
- `cargo install --path .`
- `rhizome sync`, `rhizome search`, `rhizome list`

- [ ] **Step 2: Commit**

```bash
git add README.md
git commit -m "Update README header, architecture, and quick start sections"
```

---

### Task 4: Rewrite README.md — CLI Reference

**Files:**
- Modify: `README.md`

Replace the existing CLI Reference section (lines 100–186 in original) with the complete reference for all subcommands. Use the same table format. Source all flags from `src/main.rs`.

- [ ] **Step 1: Write CLI Reference**

Subcommands to document with flag tables:

1. **`rhizome crawl <URLS...>`** — flags: `--profile`, `-d/--depth` (3), `-r/--rate-limit` (1.5), `-s/--scope` (same-domain), `-u/--user-agent`, `--ignore-noindex`, `-j/--concurrency` (4), `-v/--verbose`
2. **`rhizome seed`** — subcommands: `add <PROFILE> <URLS...>`, `remove <PROFILE> <URLS...>`, `list [PROFILE]`, `delete-profile <PROFILE>`, `config <PROFILE>` (flags: `--depth`, `--scope`, `--rate-limit`, `--concurrency`)
3. **`rhizome index`** — flags: `-v/--verbose`, `--full`
4. **`rhizome search <QUERY>`** — flags: `-l/--limit` (10), `-m/--mode` (hybrid), `-v/--verbose`, `--promote <PROFILE>`, `--include <REMOTES...>`, `--include-all`
5. **`rhizome serve`** — flags: `-v/--verbose`, `--http`, `--port`
6. **`rhizome export`** — flags: `--profile <PROFILE>`, `--domain <DOMAINS...>`, `-o/--output`, `--node-name`
7. **`rhizome import <PATH>`** — flags: `-n/--name`
8. **`rhizome remotes`** — subcommands: `list`, `remove <NAME>`
9. **`rhizome peers`** — subcommands: `list`, `add <NAME> <URL>`, `remove <NAME>`
10. **`rhizome sync <URL>`** — flags: `-d/--depth` (2), `-v/--verbose`
11. **`rhizome stats`** — no flags
12. **`rhizome list`** — flags: `-v/--verbose`
13. **`rhizome delete <URL>`** — no flags
14. **`rhizome reset <TARGET>`** — subcommands: `all`, `domain <DOMAIN>`, `index`
15. **`rhizome eval`** *(developer)* — flags: `--save-baseline`, `-v/--verbose`, `--queries`, `--qrels`, `--baseline`
16. **`rhizome eval-triage`** *(developer)* — flags: `--save-baseline`, `-v/--verbose`, `--golden-set`, `--baseline`

- [ ] **Step 2: Commit**

```bash
git add README.md
git commit -m "Add complete CLI reference covering all subcommands"
```

---

### Task 5: Rewrite README.md — Cooperative Search, Deployment, MCP, Config

**Files:**
- Modify: `README.md`

Replace everything from the old "Configuration" section onward with the new sections 6–10.

- [ ] **Step 1: Write Cooperative Search section**

Cover:
- Concept paragraph (you crawl yours, friends crawl theirs)
- **Offline sharing:** `rhizome export --profile myseeds -o my-index.rhizome` → share file → `rhizome import my-index.rhizome --name alice` → `rhizome search --include alice "query"`
- **Live peers:** `rhizome peers add alice http://alice.local:7890` → `rhizome search --include-all "query"`
- **HTTP API table:**

| Endpoint | Method | Description |
|----------|--------|-------------|
| `/api/search` | POST | Search the index (JSON body: query, limit, mode) |
| `/api/stats` | GET | Index statistics |
| `/api/seed` | POST | Add a URL to a seed profile (JSON body: url, profile) |
| `/api/seed/add` | GET | Add seed via query params (used by bookmarklet) |
| `/api/seed/bookmarklet` | GET | Returns bookmarklet JavaScript |
| `/api/health` | GET | Health check |

- [ ] **Step 2: Write Deployment section**

Cover:
- Docker systemd unit: copy `rhizome.service` to `/etc/systemd/system/`, edit `WorkingDirectory`, `systemctl enable --now rhizome`
- Native binary alternative: copy `rhizome-native.service` to `~/.config/systemd/user/`, `systemctl --user enable --now rhizome-native`
- Logs: `journalctl -u rhizome -f` / `journalctl --user -u rhizome-native -f`
- Headless: `loginctl enable-linger $USER`

- [ ] **Step 3: Write MCP Integration section**

Update existing section:
- Three tools: `search` (query, limit, mode), `get_stats`, `add_seed` (url, profile)
- Native config example (command: `rhizome`, args: `["serve"]`)
- Docker config example (command: `docker`, args with compose)

- [ ] **Step 4: Write Configuration section**

Full env var table (all 21 RHIZOME_ vars from `src/config.rs`):

| Variable | Default | Description |
|----------|---------|-------------|
| `RHIZOME_DATA_DIR` | `~/.local/share/rhizome` | Data storage directory |
| `RHIZOME_USER_AGENT` | Googlebot UA | Crawler User-Agent |
| `RHIZOME_RATE_LIMIT` | `1.5` | Requests per second |
| `RHIZOME_MAX_DEPTH` | `3` | Maximum crawl depth |
| `RHIZOME_TIMEOUT_SECS` | `30` | HTTP request timeout |
| `RHIZOME_MAX_RETRIES` | `3` | Max retries per URL |
| `RHIZOME_MAX_CONCURRENT` | `4` | Concurrent crawl requests |
| `RHIZOME_OLLAMA_URL` | `http://localhost:11434` | Ollama API endpoint |
| `RHIZOME_EMBEDDING_MODEL` | `nomic-embed-text` | Embedding model name |
| `RHIZOME_TRIAGE_MODEL` | `qwen2:1.5b` | Triage classification model |
| `RHIZOME_MIN_QUALITY_FOR_EMBEDDING` | `0.5` | Min quality score for embedding |
| `RHIZOME_MIN_CONTENT_LENGTH_FOR_EMBEDDING` | `500` | Min content length for embedding |
| `RHIZOME_ENABLE_TRIAGE` | `false` | Enable AI quality triage |
| `RHIZOME_MAX_CHUNKS_PER_PAGE` | `50` | Max chunks per page |
| `RHIZOME_BM25_WEIGHT_URL` | `1.0` | BM25 URL field weight |
| `RHIZOME_BM25_WEIGHT_TITLE` | `5.0` | BM25 title field weight |
| `RHIZOME_BM25_WEIGHT_DESCRIPTION` | `2.0` | BM25 description field weight |
| `RHIZOME_BM25_WEIGHT_CONTENT` | `1.0` | BM25 content field weight |
| `RHIZOME_TRANSPORT` | `stdio` | MCP transport mode |
| `RHIZOME_HTTP_PORT` | `7890` | HTTP server port |
| `RHIZOME_NODE_NAME` | *(empty)* | Node name for exports/peers |

TOML config example with all sections including `[server]` with peers:

```toml
[crawler]
user_agent = "..."
rate_limit = 1.5
max_depth = 3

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

- [ ] **Step 5: Write License section**

Just: `## License\n\nMIT`

- [ ] **Step 6: Commit**

```bash
git add README.md
git commit -m "Add cooperative search, deployment, and updated config documentation"
```

---

### Task 6: Final review

- [ ] **Step 1: Read the full README end-to-end and fix any inconsistencies**

Check for:
- Broken internal references
- Duplicate content between sections
- Qdrant references that slipped through
- Correct port numbers, flag names, default values

- [ ] **Step 2: Commit any fixes**

```bash
git add README.md
git commit -m "Fix README inconsistencies from final review"
```
