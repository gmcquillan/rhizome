# Default: list available recipes
default:
    @just --list

# --- Build ---

# Build in debug mode
build:
    cargo build

# Build optimized release binary
release:
    cargo build --release

# --- Test ---

# Run all tests
test:
    cargo test

# Run tests with output shown
test-verbose:
    cargo test -- --nocapture

# Run clippy lints
lint:
    cargo clippy -- -D warnings

# Format code
fmt:
    cargo fmt

# Check formatting without modifying
fmt-check:
    cargo fmt -- --check

# Run the full CI check suite (fmt + lint + test)
ci: fmt-check lint test

# --- Run ---

# Crawl and index a URL (e.g., just sync https://example.com)
sync url depth="2":
    cargo run -- sync "{{url}}" --depth {{depth}}

# Search the index
search query:
    cargo run -- search "{{query}}"

# List indexed pages
list:
    cargo run -- list --verbose

# Show crawl/storage stats
stats:
    cargo run -- stats

# Start MCP server
serve:
    cargo run -- serve

# --- Data Management ---

# Reset everything (crawl data, index, vectors)
reset-all:
    cargo run -- reset all

# Reset index only (keeps crawl data for re-indexing)
reset-index:
    cargo run -- reset index

# Reset a specific domain
reset-domain domain:
    cargo run -- reset domain "{{domain}}"

# --- Docker ---

# Start backing services (Qdrant + Ollama)
services-up:
    docker compose up -d qdrant ollama

# Stop backing services
services-down:
    docker compose down

# Pull the embedding model into Ollama
pull-model:
    docker compose exec ollama ollama pull nomic-embed-text

# Build the Docker image
docker-build:
    docker compose build rhizome

# --- Database ---

# Show database file paths and sizes
db-info:
    @echo "Data directory: ${RHIZOME_DATA_DIR:-~/.local/share/rhizome}"
    @ls -lh "${RHIZOME_DATA_DIR:-$HOME/.local/share/rhizome}"/{crawl,index}.db 2>/dev/null || echo "No databases found"
    @du -sh "${RHIZOME_DATA_DIR:-$HOME/.local/share/rhizome}/raw" 2>/dev/null || echo "No raw storage found"

# Delete all local database files (SQLite + raw storage)
db-nuke:
    rm -rf "${RHIZOME_DATA_DIR:-$HOME/.local/share/rhizome}"/{crawl.db,index.db,raw}
    @echo "Local database files removed."
