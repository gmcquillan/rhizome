# README Overhaul Design

**Date:** 2026-03-26
**Scope:** Update README.md to reflect current state; update rhizome.service to wrap Docker; fix docker-compose.yml

## Problem

The README is stale. It references Qdrant (removed), omits several features (seeds, peers, export/import, HTTP server, systemd), and doesn't tell the cooperative-search story.

## Audience

Both friends/co-op members who will share indexes and technical hobbyists who discover the project on GitHub.

## Deliverables

### 1. README.md — full rewrite in place

Section order:

1. **Header & Features** — updated tagline, feature bullets reflecting current state:
   - Fully self-contained (SQLite for everything, no Qdrant)
   - Cooperative search (export/import indexes, live peer queries)
   - Seed profiles for repeatable crawls
   - HTTP API + bookmarklet for adding seeds from the browser
   - MCP server for AI assistant integration
   - Keyword-only search works with zero external deps; Ollama needed only for semantic/hybrid

2. **Architecture** — updated table:
   | Component | What it does | Backing store |
   |-----------|-------------|---------------|
   | Crawler | Fetches pages, respects robots.txt, URL frontier | SQLite (crawl.db) + raw JSON |
   | Indexer | Chunks text, generates embeddings, builds FTS + vector index | SQLite (index.db) |
   | Search | Hybrid retrieval with reciprocal rank fusion | SQLite (index.db) |
   | MCP Server | Exposes search + seed management over JSON-RPC (stdio) | — |
   | HTTP Server | REST API for peer queries, federated search, and seed management | — |

   Dependencies section: Only **Ollama** (optional service dependency — needed for embedding generation used by semantic/hybrid search). Keyword-only search has zero external dependencies.

3. **Quick Start (Docker)** — keep docker compose flow but remove Qdrant references (see deliverable #3). Steps: clone, `docker compose up -d`, pull embedding model, sync, search. Note that keyword-only search works without pulling the Ollama model.

4. **Quick Start (From Source)** — Prerequisites: Rust 1.75+, Ollama (optional). Build, `cargo install --path .`, sync, search. Note that keyword search works without Ollama.

5. **CLI Reference** — all subcommands with flag tables:
   - `crawl` (existing, add `--profile`)
   - `seed` (add, remove, list, delete-profile, config) — NEW
   - `index` (add `--full` flag) — UPDATE
   - `search` (add `--promote`, `--include`, `--include-all`) — UPDATE
   - `serve` (add `--http`, `--port`) — UPDATE
   - `export` — NEW
   - `import` — NEW
   - `remotes` (list, remove) — NEW
   - `peers` (list, add, remove) — NEW
   - `sync` (existing, note: single URL only)
   - `stats` (existing)
   - `list` (existing)
   - `delete` (existing)
   - `reset` (existing, already documented)
   - `eval` / `eval-triage` — NEW, brief, marked as developer-facing

6. **Cooperative Search** — new section, prominent placement:
   - Concept: you crawl your corner, friends crawl theirs, share indexes
   - Workflow: `export --profile myseeds -o my-index.rhizome` → share file → `import`
   - Live peers: `peers add`, `serve --http`, `search --include-all`
   - HTTP API endpoints: `/api/search` (POST), `/api/seed` (POST), `/api/seed/add` (GET, used by bookmarklet), `/api/seed/bookmarklet` (GET, returns JS), `/api/stats` (GET), `/api/health` (GET)

7. **Deployment** — new section:
   - Docker-based systemd unit (wraps `docker compose`)
   - Install steps: copy unit, daemon-reload, enable --now
   - Checking logs with journalctl
   - `loginctl enable-linger` for headless

8. **MCP Integration** — update existing:
   - Three tools: `search`, `get_stats`, `add_seed` (new)
   - Document `add_seed` params (url, profile)
   - Keep both native and Docker config examples

9. **Configuration** — update existing:
   - Remove: `RHIZOME_QDRANT_URL`, `qdrant_url` TOML field
   - Add: `RHIZOME_HTTP_PORT`, `RHIZOME_NODE_NAME`
   - Add: `[server]` peers config in TOML example
   - Keep full env var table (all RHIZOME_ vars from config.rs)

10. **License** — MIT, unchanged

### 2. rhizome.service — rewrite to wrap Docker

Ship both a Docker Compose-based unit (primary) and keep the native-binary unit as an alternative. The Docker unit:

```ini
[Unit]
Description=Rhizome - Self-hosted web crawler and search engine
Documentation=https://github.com/gmcquillan/rhizome
After=network-online.target docker.service
Requires=docker.service

[Service]
Type=simple
WorkingDirectory=/path/to/rhizome
ExecStart=/usr/bin/docker compose up
ExecStop=/usr/bin/docker compose down
Restart=on-failure
RestartSec=10

[Install]
WantedBy=multi-user.target
```

The unit file will use a placeholder path with instructions to edit `WorkingDirectory` to point at the user's clone. This is a system-level unit (not `--user`) since Docker typically runs as root. Note for rootless Docker/Podman users: the unit can be adapted to a `--user` unit.

The existing native-binary unit (`rhizome.service` with hardened ProtectHome/BindPaths/NoNewPrivileges) will be preserved as `rhizome-native.service` for users who build from source.

### 3. docker-compose.yml — remove Qdrant

The compose file still defines a `qdrant` service and sets `RHIZOME_QDRANT_URL`. Since the code no longer uses Qdrant:
- Remove the `qdrant` service
- Remove `qdrant-data` volume
- Remove `RHIZOME_QDRANT_URL` env var
- Remove `depends_on: qdrant` (update to only reference `ollama`)
- Add `--http` to the default CMD so the container serves the HTTP API by default
- Expose port 7890 (`"7890:7890"`)

Updated compose will have just two services: `ollama` and `rhizome`.

## Out of Scope

- New features or code changes beyond docker-compose.yml cleanup
- Separate docs/ guide files (decided: single README)
- Man pages
