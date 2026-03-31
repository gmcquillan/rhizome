#!/usr/bin/env bash
# Populate the Rhizome index with eval fixture HTML files.
#
# Usage: ./eval/populate-fixtures.sh [--data-dir DIR]
#
# This script:
#   1. Reads eval/fixtures/manifest.tsv for URL -> filename mappings
#   2. Stores each HTML file in raw content storage (content-addressed)
#   3. Inserts crawl DB entries (status=completed) so the indexer picks them up
#   4. Runs `rhizome index` to build the FTS + vector index
#
# Requires: sqlite3, sha256sum, rhizome binary (cargo build first)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
FIXTURES_DIR="$SCRIPT_DIR/fixtures"
MANIFEST="$FIXTURES_DIR/manifest.tsv"

# Data directory (default: ~/.local/share/rhizome)
DATA_DIR="${1:-${RHIZOME_DATA_DIR:-$HOME/.local/share/rhizome}}"

CRAWL_DB="$DATA_DIR/crawl.db"
RAW_DIR="$DATA_DIR/raw"

echo "=== Rhizome Eval Fixture Loader ==="
echo "Fixtures: $FIXTURES_DIR"
echo "Data dir: $DATA_DIR"
echo ""

# Verify prerequisites
if [ ! -f "$MANIFEST" ]; then
    echo "ERROR: Manifest not found at $MANIFEST"
    exit 1
fi

# Create directories
mkdir -p "$DATA_DIR" "$RAW_DIR"

# Initialize crawl DB if needed
if [ ! -f "$CRAWL_DB" ]; then
    echo "Initializing crawl database..."
    sqlite3 "$CRAWL_DB" "
        CREATE TABLE IF NOT EXISTS urls (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            url TEXT NOT NULL UNIQUE,
            url_hash TEXT NOT NULL,
            domain TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            depth INTEGER NOT NULL DEFAULT 0,
            priority INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now')),
            last_crawled_at TEXT,
            content_hash TEXT,
            http_status INTEGER,
            error_message TEXT,
            retry_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_urls_status ON urls(status);
        CREATE INDEX IF NOT EXISTS idx_urls_domain ON urls(domain);
        CREATE INDEX IF NOT EXISTS idx_urls_priority ON urls(priority DESC, id ASC);
        CREATE INDEX IF NOT EXISTS idx_urls_url_hash ON urls(url_hash);

        CREATE TABLE IF NOT EXISTS robots_cache (
            domain TEXT PRIMARY KEY,
            content TEXT NOT NULL,
            fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
            expires_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS domain_state (
            domain TEXT PRIMARY KEY,
            last_request_at TEXT,
            requests_today INTEGER NOT NULL DEFAULT 0,
            consecutive_errors INTEGER NOT NULL DEFAULT 0
        );
    "
fi

COUNT=0
SKIPPED=0

# Process each fixture
while IFS=$'\t' read -r url filename; do
    # Skip header and comments
    [[ "$url" == "url" || "$url" == \#* || -z "$url" ]] && continue

    FILEPATH="$FIXTURES_DIR/$filename"
    if [ ! -f "$FILEPATH" ]; then
        echo "WARNING: Missing fixture file: $filename"
        continue
    fi

    # Content-addressed storage: SHA-256 hash -> sharded path
    CONTENT_HASH=$(sha256sum "$FILEPATH" | cut -d' ' -f1)
    SHARD="${CONTENT_HASH:0:2}"
    REST="${CONTENT_HASH:2}"
    DEST_DIR="$RAW_DIR/$SHARD"
    DEST_FILE="$DEST_DIR/${REST}.html"

    mkdir -p "$DEST_DIR"
    cp "$FILEPATH" "$DEST_FILE"

    # Extract domain from URL
    DOMAIN=$(echo "$url" | sed -E 's|https?://([^/]+).*|\1|' | sed 's/^www\.//')

    # URL hash (same as Rust's hash: SHA-256 of the URL string)
    URL_HASH=$(echo -n "$url" | sha256sum | cut -d' ' -f1)

    # Insert into crawl DB (skip if already exists)
    sqlite3 "$CRAWL_DB" "
        INSERT OR IGNORE INTO urls (url, url_hash, domain, status, content_hash, http_status, last_crawled_at)
        VALUES ('$url', '$URL_HASH', '$DOMAIN', 'completed', '$CONTENT_HASH', 200, datetime('now'));
    " 2>/dev/null

    if [ $? -eq 0 ]; then
        COUNT=$((COUNT + 1))
    else
        SKIPPED=$((SKIPPED + 1))
    fi
done < "$MANIFEST"

echo "Loaded $COUNT fixtures into raw storage ($SKIPPED already existed)"
echo ""

# Run the indexer
echo "Running rhizome index..."
cd "$SCRIPT_DIR/.."
cargo run --quiet -- index

echo ""
echo "=== Done ==="
echo "Run 'cargo run -- eval --verbose' to evaluate search quality"
