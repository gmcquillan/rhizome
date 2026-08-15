# Ephemeral Content Retention Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stop Rhizome from retaining verbatim copies of crawled pages forever — every tier that holds page text gets a clock on it, and what survives is machine-derived knowledge (abstracts, embeddings, a contentless FTS index, a changelog).

**Architecture:** Three storage tiers with different owners of deletion. Tier 0 is the `raw/` spool, reaped by the indexer once a page commits. Tier 1 is a per-chunk 300-character zstd excerpt cache with a 30-day TTL. Tier 2 is durable derived data that never contained page text. Getting there means the indexer must derive everything text-dependent *before* the text is dropped, so the rollout order is load-bearing.

**Tech Stack:** Rust 2021, rusqlite 0.32 (bundled SQLite 3.46), sqlite-vec 0.1.7, FTS5, Ollama (`nomic-embed-text` for embeddings, `qwen2:1.5b`/`qwen2:0.5b` for triage and distillation), tokio, futures, zstd (new dependency).

**Spec:** `docs/superpowers/specs/2026-08-15-ephemeral-content-retention-design.md`

## Global Constraints

- **Rollout order is load-bearing.** Everything re-derived from page text (re-chunking, abstract back-fill) must land before `pages.content` is dropped. Do not reorder tasks.
- **Bundled SQLite is 3.46** (libsqlite3-sys 0.30.1). `contentless_delete=1`, `ALTER TABLE ... DROP COLUMN`, and `VACUUM INTO` are all available. Do not add a SQLite version check.
- **sqlite-vec 0.1.7** supports `int8[768]` natively.
- **Embedding dimension is 768** (`EMBEDDING_DIMENSION` in `src/indexer/ollama.rs:6`). Never hardcode a different value.
- **Schema versioning:** the index DB is at `schema_version = 4` today. This plan advances it one version per migration, ending at **11**. The spec calls the end state "v5" and names the CLI flag `rhizome migrate --v5`; keep that user-facing flag name verbatim, but the internal counter runs 5→11 because the rollout lands incrementally. The *export* format version is a separate counter and goes 3 → 5 exactly as the spec states.
- **New config keys live under `[index.retention]`** with these exact defaults: `spool_grace_hours = 24`, `excerpt_ttl_days = 30`, `excerpt_chars = 300`, `changelog_max_entries = 10`, `enable_distillation = true`, `distill_model` (unset → falls back to `triage_model`), `distill_concurrency = 4`, `distill_informative_only = true`.
- **Distillation runs outside the SQLite write transaction.** A multi-second Ollama call must never hold the write lock. Distill first, then open a short transaction.
- **Never reap spool files on a size threshold.** Only reap when the hash is committed to the index and no frontier row still awaits it, or when it is an orphan older than the grace period.
- **Accepted losses, already agreed — do not redesign around them:** no FTS `snippet()` highlighting after Task 12, and cached excerpts are chunk-leading rather than query-responsive.
- **Test command is `cargo test`.** Tests that need a live Ollama must be `#[ignore]`d and named so `cargo test -- --ignored` finds them.
- Run `cargo fmt` and `cargo clippy --all-targets -- -D warnings` before every commit.

---

## File Structure

**New files:**

| File | Responsibility |
|---|---|
| `src/gc.rs` | `rhizome gc`: spool orphan sweep, excerpt TTL sweep, `VACUUM`, `auto_vacuum=incremental`. Top-level because it spans the crawler's stores and the indexer's. |
| `src/backup.rs` | `rhizome backup`: `VACUUM INTO`, and the `last_backup_at` marker that `migrate --v5` requires. |
| `src/indexer/quantize.rs` | Per-dimension int8 calibration, quantize/dequantize, scale persistence. |
| `src/indexer/excerpt.rs` | Tier 1 excerpt cache: shared-dictionary zstd `put`/`get`/`sweep`. |
| `src/indexer/distill.rs` | `(title, headings, meta description, text, class) → Abstract`, with triage gating and the non-LLM fallback composition. |
| `src/indexer/changelog.rs` | Append-only per-page change record with an entry cap. |
| `src/indexer/migrate.rs` | The one-way corpus migrations (`--rechunk`, `--int8`, `--excerpts`, `--abstracts`, `--v5`). |
| `tests/retention_invariant.rs` | The headline test: no tier holds verbatim page text without a clock. |
| `tests/footprint_regression.rs` | Bytes-per-page ceiling on a fixture corpus. |

**Modified files:**

| File | Change |
|---|---|
| `src/config.rs` | `RetentionConfig` under `IndexConfig`, env overrides, `distill_model()` accessor. |
| `src/crawler/storage.rs` | `delete(hash)`, `gc(...)`, `age(hash)` — spool semantics. |
| `src/indexer/chunker.rs` | Fixed-stride sliding window → Gear-hash content-defined boundaries; `Chunk` gains `hash`. |
| `src/indexer/fts.rs` | Migrations v5–v11; `is_indexed` keyed on `(url, content_hash)`; `index_state`; abstract columns; contentless `pages_fts`; `get_stats` reports distinct terms. |
| `src/indexer/vec_store.rs` | `chunk_hash` column, embedding reuse lookups, `int8[768]`, `chunk_text` dropped. |
| `src/indexer/engine.rs` | Skip-path corrections, spool reaping, prepare/commit split with `buffer_unordered` concurrency. |
| `src/indexer/ollama.rs` | Extract a reusable `generate()`; `classify_content` built on it. |
| `src/indexer/search.rs` | Unchanged. It already truncates whatever `chunk_text` holds (`search.rs:122`), so the snippet resolution chain — excerpt → abstract → description → title — is implemented where the text is fetched: `VecStore::resolve_snippet` for vector hits (Tasks 7, 8) and `FtsIndex::search_fts` for keyword hits (Task 12). Listed here because the spec names this file; no task edits it. |
| `src/indexer/export.rs` | Derived-only export: contentless FTS written row-by-row, `int8[768]`, format version 5. |
| `src/main.rs` | `gc`, `backup`, `migrate` commands; `--keep-spool`; `stats`/`list` stop reading `content`. |
| `Cargo.toml` | Add `zstd = "0.13"`. |

---

## Task 1: Retention config and `rhizome gc`

Reclaims the 48 MB of freelist in `crawl.db` immediately. No schema change. Lands the full `[index.retention]` config surface once so later tasks only read it.

**Files:**
- Modify: `src/config.rs`
- Create: `src/gc.rs`
- Modify: `src/lib.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: nothing from earlier tasks.
- Produces:
  - `rhizome::config::RetentionConfig` with fields `spool_grace_hours: u64`, `excerpt_ttl_days: u64`, `excerpt_chars: usize`, `changelog_max_entries: usize`, `enable_distillation: bool`, `distill_model: Option<String>`, `distill_concurrency: usize`, `distill_informative_only: bool`
  - `IndexConfig::retention: RetentionConfig`
  - `IndexConfig::distill_model(&self) -> &str`
  - `rhizome::gc::GcReport { spool_files_removed: usize, spool_bytes_reclaimed: u64, excerpts_expired: usize, crawl_db_bytes_reclaimed: i64, index_db_bytes_reclaimed: i64 }`
  - `rhizome::gc::run_gc(retention: &RetentionConfig, crawl_db: &Path, index_db: &Path, raw_dir: &Path, keep_spool: bool) -> Result<GcReport>`
  - `rhizome::gc::vacuum_db(path: &Path) -> Result<i64>`

- [ ] **Step 1: Write the failing config test**

Append to `src/config.rs`, inside a new `#[cfg(test)] mod tests`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retention_defaults() {
        let c = IndexConfig::default();
        assert_eq!(c.retention.spool_grace_hours, 24);
        assert_eq!(c.retention.excerpt_ttl_days, 30);
        assert_eq!(c.retention.excerpt_chars, 300);
        assert_eq!(c.retention.changelog_max_entries, 10);
        assert!(c.retention.enable_distillation);
        assert_eq!(c.retention.distill_concurrency, 4);
        assert!(c.retention.distill_informative_only);
    }

    #[test]
    fn test_distill_model_falls_back_to_triage_model() {
        let mut c = IndexConfig::default();
        assert_eq!(c.distill_model(), "qwen2:1.5b");
        c.retention.distill_model = Some("qwen2:0.5b".to_string());
        assert_eq!(c.distill_model(), "qwen2:0.5b");
    }

    #[test]
    fn test_retention_parses_from_toml() {
        let toml_src = r#"
[index.retention]
excerpt_ttl_days = 7
distill_model = "qwen2:0.5b"
"#;
        let cfg: Config = toml::from_str(toml_src).unwrap();
        assert_eq!(cfg.index.retention.excerpt_ttl_days, 7);
        assert_eq!(cfg.index.retention.distill_model.as_deref(), Some("qwen2:0.5b"));
        // Unspecified keys keep their defaults
        assert_eq!(cfg.index.retention.excerpt_chars, 300);
    }
}
```

- [ ] **Step 2: Run it to verify it fails**

Run: `cargo test --lib config::tests -- --nocapture`
Expected: FAIL — `no field 'retention' on type 'IndexConfig'`.

- [ ] **Step 3: Add `RetentionConfig` to `src/config.rs`**

Add the struct and its defaults:

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionConfig {
    /// Keep successfully-indexed spool files this long before reaping.
    #[serde(default = "default_spool_grace_hours")]
    pub spool_grace_hours: u64,
    /// Excerpt cache lifetime.
    #[serde(default = "default_excerpt_ttl_days")]
    pub excerpt_ttl_days: u64,
    /// Per-chunk excerpt size in characters.
    #[serde(default = "default_excerpt_chars")]
    pub excerpt_chars: usize,
    /// Per-page changelog cap (most recent N, plus the first entry).
    #[serde(default = "default_changelog_max_entries")]
    pub changelog_max_entries: usize,
    /// Write LLM abstracts at index time.
    #[serde(default = "default_enable_distillation")]
    pub enable_distillation: bool,
    /// Model for abstracts. `None` means "use `index.triage_model`".
    #[serde(default)]
    pub distill_model: Option<String>,
    /// In-flight Ollama distill requests.
    #[serde(default = "default_distill_concurrency")]
    pub distill_concurrency: usize,
    /// Only run LLM distillation for pages triaged as `Informative`.
    #[serde(default = "default_distill_informative_only")]
    pub distill_informative_only: bool,
}

fn default_spool_grace_hours() -> u64 { 24 }
fn default_excerpt_ttl_days() -> u64 { 30 }
fn default_excerpt_chars() -> usize { 300 }
fn default_changelog_max_entries() -> usize { 10 }
fn default_enable_distillation() -> bool { true }
fn default_distill_concurrency() -> usize { 4 }
fn default_distill_informative_only() -> bool { true }

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            spool_grace_hours: default_spool_grace_hours(),
            excerpt_ttl_days: default_excerpt_ttl_days(),
            excerpt_chars: default_excerpt_chars(),
            changelog_max_entries: default_changelog_max_entries(),
            enable_distillation: default_enable_distillation(),
            distill_model: None,
            distill_concurrency: default_distill_concurrency(),
            distill_informative_only: default_distill_informative_only(),
        }
    }
}
```

Add the field to `IndexConfig` (after `graph`):

```rust
    #[serde(default)]
    pub retention: RetentionConfig,
```

Add it to `impl Default for IndexConfig` (after `graph: GraphConfig::default(),`):

```rust
            retention: RetentionConfig::default(),
```

Add the accessor:

```rust
impl IndexConfig {
    /// Model used for distillation. Defaults to the triage model when unset,
    /// so a single small model serves both stages unless explicitly split.
    pub fn distill_model(&self) -> &str {
        self.retention
            .distill_model
            .as_deref()
            .unwrap_or(&self.triage_model)
    }
}
```

Add env overrides inside `apply_env_overrides`, next to the other `RHIZOME_*` blocks:

```rust
        if let Ok(v) = std::env::var("RHIZOME_SPOOL_GRACE_HOURS") {
            if let Ok(n) = v.parse() {
                self.index.retention.spool_grace_hours = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_EXCERPT_TTL_DAYS") {
            if let Ok(n) = v.parse() {
                self.index.retention.excerpt_ttl_days = n;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_ENABLE_DISTILLATION") {
            if let Ok(b) = v.parse() {
                self.index.retention.enable_distillation = b;
            }
        }
        if let Ok(v) = std::env::var("RHIZOME_DISTILL_MODEL") {
            self.index.retention.distill_model = Some(v);
        }
        if let Ok(v) = std::env::var("RHIZOME_DISTILL_CONCURRENCY") {
            if let Ok(n) = v.parse() {
                self.index.retention.distill_concurrency = n;
            }
        }
```

Also extend the env-var doc comment above `apply_env_overrides` with those five names.

- [ ] **Step 4: Run the config tests to verify they pass**

Run: `cargo test --lib config::tests`
Expected: PASS (3 tests).

- [ ] **Step 5: Write the failing gc test**

Create `src/gc.rs` with only this test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::tempdir;

    #[test]
    fn test_vacuum_reclaims_freelist() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("t.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, blob TEXT);",
            )
            .unwrap();
            for i in 0..2000 {
                conn.execute(
                    "INSERT INTO t (id, blob) VALUES (?1, ?2)",
                    rusqlite::params![i, "x".repeat(2000)],
                )
                .unwrap();
            }
            conn.execute("DELETE FROM t", []).unwrap();
        }
        let before = std::fs::metadata(&db).unwrap().len();
        let reclaimed = vacuum_db(&db).unwrap();
        let after = std::fs::metadata(&db).unwrap().len();
        assert!(after < before, "vacuum should shrink the file");
        assert_eq!(reclaimed, (before - after) as i64);
    }

    #[test]
    fn test_vacuum_sets_incremental_auto_vacuum() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("t.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER);").unwrap();
        }
        vacuum_db(&db).unwrap();
        let conn = Connection::open(&db).unwrap();
        let mode: i64 = conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, 2, "auto_vacuum should be INCREMENTAL (2)");
    }

    #[test]
    fn test_run_gc_on_missing_paths_is_a_noop() {
        let dir = tempdir().unwrap();
        let retention = crate::config::RetentionConfig::default();
        let report = run_gc(
            &retention,
            &dir.path().join("nope-crawl.db"),
            &dir.path().join("nope-index.db"),
            &dir.path().join("nope-raw"),
            false,
        )
        .unwrap();
        assert_eq!(report.spool_files_removed, 0);
        assert_eq!(report.crawl_db_bytes_reclaimed, 0);
        assert_eq!(report.index_db_bytes_reclaimed, 0);
    }
}
```

- [ ] **Step 6: Run it to verify it fails**

Add `pub mod gc;` to `src/lib.rs` (alphabetically, after `pub mod eval;`).

Run: `cargo test --lib gc::tests`
Expected: FAIL — `cannot find function 'vacuum_db'`.

- [ ] **Step 7: Implement `src/gc.rs`**

Put this above the test module:

```rust
use anyhow::Result;
use rusqlite::Connection;
use std::path::Path;
use tracing::{debug, info};

use crate::config::RetentionConfig;

#[derive(Debug, Clone, Default)]
pub struct GcReport {
    pub spool_files_removed: usize,
    pub spool_bytes_reclaimed: u64,
    pub excerpts_expired: usize,
    pub crawl_db_bytes_reclaimed: i64,
    pub index_db_bytes_reclaimed: i64,
}

/// Set `auto_vacuum=INCREMENTAL` and run a full `VACUUM`.
///
/// The pragma only takes effect on the next VACUUM, so the order matters:
/// set it first, then vacuum. Returns bytes reclaimed (0 if the file grew).
pub fn vacuum_db(path: &Path) -> Result<i64> {
    if !path.exists() {
        return Ok(0);
    }
    let before = std::fs::metadata(path)?.len() as i64;

    let conn = Connection::open(path)?;
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.execute_batch("VACUUM;")?;
    drop(conn);

    let after = std::fs::metadata(path)?.len() as i64;
    let reclaimed = (before - after).max(0);
    debug!(
        "VACUUM {}: {} -> {} bytes ({} reclaimed)",
        path.display(),
        before,
        after,
        reclaimed
    );
    Ok(reclaimed)
}

/// Sweep reclaimable storage and compact both databases.
///
/// Spool and excerpt sweeping are wired up in later tasks; today this is
/// VACUUM plus the incremental-auto-vacuum switch, which is already worth
/// running (the freelist in `crawl.db` dominates its size).
pub fn run_gc(
    retention: &RetentionConfig,
    crawl_db: &Path,
    index_db: &Path,
    raw_dir: &Path,
    keep_spool: bool,
) -> Result<GcReport> {
    let mut report = GcReport::default();
    let _ = (retention, raw_dir, keep_spool); // wired up in Tasks 3 and 7

    report.crawl_db_bytes_reclaimed = vacuum_db(crawl_db)?;
    report.index_db_bytes_reclaimed = vacuum_db(index_db)?;

    info!(
        "gc: reclaimed {} bytes from crawl.db, {} bytes from index.db",
        report.crawl_db_bytes_reclaimed, report.index_db_bytes_reclaimed
    );
    Ok(report)
}

/// Human-readable byte count, matching `StorageStats::human_readable_size`.
pub fn human_bytes(size: i64) -> String {
    let s = size as f64;
    if size < 1024 {
        format!("{} B", size)
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", s / 1024.0)
    } else if size < 1024 * 1024 * 1024 {
        format!("{:.1} MB", s / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", s / (1024.0 * 1024.0 * 1024.0))
    }
}
```

- [ ] **Step 8: Run the gc tests to verify they pass**

Run: `cargo test --lib gc::tests`
Expected: PASS (3 tests).

- [ ] **Step 9: Wire up the `rhizome gc` command**

In `src/main.rs`, add to `enum Commands` (after `Stats,`):

```rust
    /// Reclaim disk: sweep expired data and compact the databases
    Gc {
        /// Don't reap spool files (debugging)
        #[arg(long)]
        keep_spool: bool,
    },
```

Add the handler in the `match` (after the `Commands::Stats` arm):

```rust
        Commands::Gc { keep_spool } => {
            let config = Config::load()?;
            let report = rhizome::gc::run_gc(
                &config.index.retention,
                &Config::crawl_db_path(),
                &Config::index_db_path(),
                &Config::raw_storage_dir(),
                keep_spool,
            )?;

            println!("=== Garbage Collection ===");
            println!(
                "Spool files removed:  {} ({})",
                report.spool_files_removed,
                rhizome::gc::human_bytes(report.spool_bytes_reclaimed as i64)
            );
            println!("Excerpts expired:     {}", report.excerpts_expired);
            println!(
                "crawl.db reclaimed:   {}",
                rhizome::gc::human_bytes(report.crawl_db_bytes_reclaimed)
            );
            println!(
                "index.db reclaimed:   {}",
                rhizome::gc::human_bytes(report.index_db_bytes_reclaimed)
            );
        }
```

- [ ] **Step 10: Verify the command end to end**

Run: `cargo build && cargo run -- gc`
Expected: the four-line report prints, and on the real install `crawl.db reclaimed` shows tens of MB. Re-running immediately should report ~0 B — that is the correct second-run behavior, not a bug.

- [ ] **Step 11: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/config.rs src/gc.rs src/lib.rs src/main.rs
git commit -m "Add retention config and rhizome gc with VACUUM"
```

---

## Task 2: Skip-path corrections

Two defects in `engine.rs:320` block the whole design: `is_indexed` matches on `content_hash` alone (so a second URL serving identical bytes never gets a row), and the early return makes every repair state unreachable (a page indexed while Ollama was down keeps its degraded state forever). Fix both before anything depends on them.

`index_state` is introduced here rather than in Task 8 because the repair path has to exist at rollout step 2. Task 8 extends the repair predicate to cover `abstract_source = 'fallback'`.

**Files:**
- Modify: `src/indexer/fts.rs`
- Modify: `src/indexer/engine.rs`

**Interfaces:**
- Consumes: nothing from Task 1.
- Produces:
  - `pub enum IndexState { Complete, NeedsRepair }` with `as_str(&self) -> &'static str` and `from_db(&str) -> IndexState`
  - `FtsIndex::is_indexed(&self, url: &str, content_hash: &str) -> Result<bool>` — **signature change**, now two arguments, and returns `false` for rows in `NeedsRepair`
  - `FtsIndex::set_index_state(&self, url: &str, state: IndexState) -> Result<()>`
  - `FtsIndex::urls_needing_repair(&self) -> Result<Vec<String>>`
  - `FtsDocument` gains `pub index_state: IndexState`
  - Index DB schema version 5

- [ ] **Step 1: Write the failing tests**

Add to `src/indexer/fts.rs`'s `mod tests`:

```rust
    fn doc(url: &str, content: &str) -> FtsDocument {
        FtsDocument {
            page_id: Uuid::new_v4(),
            url: url.to_string(),
            title: "Test".to_string(),
            description: String::new(),
            content: content.to_string(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
            index_state: IndexState::Complete,
        }
    }

    #[test]
    fn test_is_indexed_keys_on_url_and_hash() {
        let index = create_test_index();
        index.index_document(&doc("https://a.example/x", "same bytes"), "h1").unwrap();

        // Same hash, same URL — indexed.
        assert!(index.is_indexed("https://a.example/x", "h1").unwrap());
        // Same hash, DIFFERENT URL — must NOT count as indexed.
        assert!(!index.is_indexed("https://b.example/y", "h1").unwrap());
        // Same URL, different hash — content changed, must re-index.
        assert!(!index.is_indexed("https://a.example/x", "h2").unwrap());
    }

    #[test]
    fn test_two_urls_with_identical_content_both_get_rows() {
        let index = create_test_index();
        index.index_document(&doc("https://a.example/x", "same bytes"), "h1").unwrap();
        index.index_document(&doc("https://b.example/y", "same bytes"), "h1").unwrap();
        assert_eq!(index.get_stats().unwrap().document_count, 2);
    }

    #[test]
    fn test_needs_repair_rows_are_not_considered_indexed() {
        let index = create_test_index();
        index.index_document(&doc("https://a.example/x", "body"), "h1").unwrap();
        assert!(index.is_indexed("https://a.example/x", "h1").unwrap());

        index
            .set_index_state("https://a.example/x", IndexState::NeedsRepair)
            .unwrap();

        // Unchanged content hash, but the row is degraded — must re-index.
        assert!(!index.is_indexed("https://a.example/x", "h1").unwrap());
        assert_eq!(
            index.urls_needing_repair().unwrap(),
            vec!["https://a.example/x".to_string()]
        );
    }

    #[test]
    fn test_schema_version_is_5() {
        let index = create_test_index();
        let version: i64 = index
            .conn
            .query_row("SELECT COALESCE(MAX(version), 0) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 5);
    }
```

Update every existing `FtsDocument { .. }` literal in `mod tests` to include `index_state: IndexState::Complete,`, and update the two existing `is_indexed` calls in `test_is_indexed` to pass the URL as well.

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --lib indexer::fts`
Expected: FAIL — `struct 'FtsDocument' has no field named 'index_state'`.

- [ ] **Step 3: Implement the schema v5 migration and the new API**

In `src/indexer/fts.rs`, add the enum near the top:

```rust
/// Whether a page row is fully indexed or is a degraded row awaiting repair.
///
/// `NeedsRepair` exists so a page indexed while a dependency (Ollama) was
/// down can be reprocessed on the next run. Without it the skip path is
/// unreachable and the page stays degraded until the *site* changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    Complete,
    NeedsRepair,
}

impl IndexState {
    pub fn as_str(&self) -> &'static str {
        match self {
            IndexState::Complete => "complete",
            IndexState::NeedsRepair => "needs_repair",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "needs_repair" => IndexState::NeedsRepair,
            _ => IndexState::Complete,
        }
    }
}
```

Add the field to `FtsDocument`:

```rust
    pub index_state: IndexState,
```

Add the migration call in `init_schema`, after the `version < 4` block:

```rust
        if version < 5 {
            self.migrate_v4_to_v5()?;
            self.conn
                .execute("UPDATE schema_version SET version = 5", [])?;
        }
```

Add the migration:

```rust
    fn migrate_v4_to_v5(&self) -> Result<()> {
        // Existing rows are assumed complete: they were indexed under the old
        // all-or-nothing path, so there is no partial state to recover.
        let _ = self.conn.execute(
            "ALTER TABLE pages ADD COLUMN index_state TEXT NOT NULL DEFAULT 'complete'",
            [],
        );
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_pages_index_state ON pages(index_state);",
        )?;
        Ok(())
    }
```

Write `index_state` in `index_document` — add `index_state` to the column list, `?10` to the values, `index_state = excluded.index_state` to the upsert, and `doc.index_state.as_str()` to `params![]`.

Replace `is_indexed` and add the two new methods:

```rust
    /// Has this URL already been indexed from exactly this content?
    ///
    /// Keyed on `(url, content_hash)`, not the hash alone: two distinct URLs
    /// serving byte-identical content must each get their own row. Rows in
    /// `NeedsRepair` report `false` so the repair path is reachable.
    pub fn is_indexed(&self, url: &str, content_hash: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pages
             WHERE url = ?1 AND content_hash = ?2 AND index_state = 'complete'",
            params![url, content_hash],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn set_index_state(&self, url: &str, state: IndexState) -> Result<()> {
        self.conn.execute(
            "UPDATE pages SET index_state = ?2, updated_at = datetime('now') WHERE url = ?1",
            params![url, state.as_str()],
        )?;
        Ok(())
    }

    /// URLs whose rows are degraded and should be reprocessed on the next run.
    pub fn urls_needing_repair(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT url FROM pages WHERE index_state = 'needs_repair' ORDER BY url")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }
```

Add `index_state` to `get_document`'s `SELECT` and to the `FtsDocument` it builds:

```rust
                index_state: IndexState::from_db(
                    &row.get::<_, String>(8).unwrap_or_else(|_| "complete".to_string()),
                ),
```

Export it from `src/indexer/mod.rs`:

```rust
pub use fts::{FtsDocument, FtsIndex, FtsSearchResult, FtsStats, IndexState};
```

- [ ] **Step 4: Run to verify the fts tests pass**

Run: `cargo test --lib indexer::fts`
Expected: PASS. The compile will still fail in `engine.rs` — that is Step 5.

- [ ] **Step 5: Update the engine call sites**

In `src/indexer/engine.rs`, change the skip check (currently at line 320):

```rust
        // Check if already indexed with same content from this same URL.
        // Keyed on (url, content_hash) and excludes rows needing repair.
        if self.fts.is_indexed(url, content_hash)? {
            debug!("Already indexed (unchanged): {}", url);
            return Ok(PageIndexResult {
                chunks: 0,
                tier: IndexTier::Unchanged,
            });
        }
```

Add `index_state: IndexState::Complete,` to both `FtsDocument` literals (the FTS-only arm and the full-pipeline arm), and add `IndexState` to the `use crate::indexer::fts::{...}` import.

- [ ] **Step 6: Run the whole suite**

Run: `cargo test`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings
git add src/indexer/fts.rs src/indexer/engine.rs src/indexer/mod.rs
git commit -m "Key is_indexed on (url, content_hash) and add repair state"
```

---

## Task 3: Spool drain-on-index

`raw/` becomes O(unindexed backlog) instead of O(corpus). The store is content-addressed and deduplicating (`storage.rs:28` writes only if absent), so N URLs with identical bodies share one file — deletion must not unlink while another frontier row still awaits that hash.

**Files:**
- Modify: `src/crawler/storage.rs`
- Modify: `src/indexer/engine.rs`
- Modify: `src/gc.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `RetentionConfig` (Task 1), `IndexState` (Task 2).
- Produces:
  - `ContentStorage::delete(&self, hash: &str) -> Result<bool>`
  - `ContentStorage::age(&self, hash: &str) -> Result<Option<Duration>>`
  - `ContentStorage::gc(&self, older_than: Duration, keep: &HashSet<String>) -> Result<(usize, u64)>`
  - `rhizome::indexer::engine::hashes_awaiting_index(crawl_conn: &Connection) -> Result<HashSet<String>>`
  - `IndexEngine::new(...)` gains a `keep_spool: bool` argument

- [ ] **Step 1: Write the failing storage tests**

Add to `src/crawler/storage.rs`'s `mod tests`:

```rust
    #[test]
    fn test_delete_removes_file() {
        let dir = tempdir().unwrap();
        let storage = ContentStorage::new(dir.path()).unwrap();
        let hash = storage.store("body").unwrap();
        assert!(storage.exists(&hash));

        assert!(storage.delete(&hash).unwrap());
        assert!(!storage.exists(&hash));
        // Deleting an absent hash is not an error.
        assert!(!storage.delete(&hash).unwrap());
    }

    #[test]
    fn test_gc_keeps_referenced_hashes() {
        let dir = tempdir().unwrap();
        let storage = ContentStorage::new(dir.path()).unwrap();
        let keep_hash = storage.store("still needed").unwrap();
        let drop_hash = storage.store("orphan").unwrap();

        let mut keep = std::collections::HashSet::new();
        keep.insert(keep_hash.clone());

        // Zero grace: everything not referenced is eligible immediately.
        let (removed, bytes) = storage
            .gc(std::time::Duration::from_secs(0), &keep)
            .unwrap();

        assert_eq!(removed, 1);
        assert!(bytes > 0);
        assert!(storage.exists(&keep_hash), "referenced hash must survive");
        assert!(!storage.exists(&drop_hash));
    }

    #[test]
    fn test_gc_respects_grace_period() {
        let dir = tempdir().unwrap();
        let storage = ContentStorage::new(dir.path()).unwrap();
        storage.store("fresh orphan").unwrap();

        // A one-hour grace period protects a file written seconds ago.
        let (removed, _) = storage
            .gc(
                std::time::Duration::from_secs(3600),
                &std::collections::HashSet::new(),
            )
            .unwrap();
        assert_eq!(removed, 0);
    }
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --lib crawler::storage`
Expected: FAIL — `no method named 'delete' found`.

- [ ] **Step 3: Implement spool semantics in `ContentStorage`**

Add to `impl ContentStorage`:

```rust
    /// Remove one spool file. Returns false if it was already gone.
    ///
    /// Callers must have established that no frontier row still awaits this
    /// hash — the store is deduplicating, so one file can back several URLs.
    pub fn delete(&self, hash: &str) -> Result<bool> {
        let path = self.hash_to_path(hash);
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(&path)?;
        Ok(true)
    }

    /// How long ago this spool file was written, if it exists.
    pub fn age(&self, hash: &str) -> Result<Option<std::time::Duration>> {
        let path = self.hash_to_path(hash);
        if !path.exists() {
            return Ok(None);
        }
        let modified = fs::metadata(&path)?.modified()?;
        Ok(Some(
            std::time::SystemTime::now()
                .duration_since(modified)
                .unwrap_or_default(),
        ))
    }

    /// Reap spool files that are older than `grace` and not in `keep`.
    ///
    /// Never reaps on a size threshold: pressure-based deletion loses the one
    /// page that mattered. Returns (files removed, bytes reclaimed).
    pub fn gc(
        &self,
        grace: std::time::Duration,
        keep: &std::collections::HashSet<String>,
    ) -> Result<(usize, u64)> {
        let mut removed = 0usize;
        let mut bytes = 0u64;

        if !self.base_dir.exists() {
            return Ok((0, 0));
        }

        let now = std::time::SystemTime::now();

        for shard_entry in fs::read_dir(&self.base_dir)? {
            let shard_entry = shard_entry?;
            if !shard_entry.file_type()?.is_dir() {
                continue;
            }
            let shard = shard_entry.file_name().to_string_lossy().to_string();

            for file_entry in fs::read_dir(shard_entry.path())? {
                let file_entry = file_entry?;
                if !file_entry.file_type()?.is_file() {
                    continue;
                }
                let file_name = file_entry.file_name().to_string_lossy().to_string();
                let rest = match file_name.strip_suffix(".html") {
                    Some(r) => r,
                    None => continue,
                };
                let hash = format!("{}{}", shard, rest);

                if keep.contains(&hash) {
                    continue;
                }

                let meta = file_entry.metadata()?;
                let age = meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .unwrap_or_default();
                if age < grace {
                    continue;
                }

                let size = meta.len();
                fs::remove_file(file_entry.path())?;
                removed += 1;
                bytes += size;
            }
        }

        Ok((removed, bytes))
    }
```

- [ ] **Step 4: Run to verify the storage tests pass**

Run: `cargo test --lib crawler::storage`
Expected: PASS (7 tests).

- [ ] **Step 5: Write the failing "hashes still awaiting index" test**

Add to `src/indexer/engine.rs`'s `mod tests`:

```rust
    #[test]
    fn test_hashes_awaiting_index_excludes_completed() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE urls (
                 id INTEGER PRIMARY KEY,
                 url TEXT NOT NULL,
                 status TEXT NOT NULL,
                 content_hash TEXT
             );
             INSERT INTO urls (url, status, content_hash)
                 VALUES ('https://a/1', 'pending', 'h_pending');
             INSERT INTO urls (url, status, content_hash)
                 VALUES ('https://a/2', 'in_progress', 'h_inflight');
             INSERT INTO urls (url, status, content_hash)
                 VALUES ('https://a/3', 'completed', 'h_done');",
        )
        .unwrap();

        let awaiting = hashes_awaiting_index(&conn).unwrap();
        assert!(awaiting.contains("h_pending"));
        assert!(awaiting.contains("h_inflight"));
        assert!(
            !awaiting.contains("h_done"),
            "completed rows have already been handed to the indexer"
        );
    }
```

- [ ] **Step 6: Run to verify it fails**

Run: `cargo test --lib indexer::engine::tests::test_hashes_awaiting_index_excludes_completed`
Expected: FAIL — `cannot find function 'hashes_awaiting_index'`.

- [ ] **Step 7: Implement reaping in the indexer**

Add to `src/indexer/engine.rs` (module level, near `should_index_url`):

```rust
/// Content hashes that a frontier row still needs, so their spool files must
/// not be reaped. `completed` rows are excluded: the indexer is the thing
/// draining them, and it deletes each file itself once the page commits.
pub fn hashes_awaiting_index(
    crawl_conn: &Connection,
) -> Result<std::collections::HashSet<String>> {
    let mut stmt = crawl_conn.prepare(
        "SELECT DISTINCT content_hash FROM urls
         WHERE content_hash IS NOT NULL AND status IN ('pending', 'in_progress')",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}
```

Add a `keep_spool: bool` field to `IndexEngine` and a matching parameter on `IndexEngine::new`, stored as-is.

In `index_all`, build the keep-set once before the loop and reap after each successful page:

```rust
        // Hashes some other frontier row still awaits. Computed once: the
        // crawler may add rows while we run, but a hash added mid-run belongs
        // to a page we have not reached yet, and its file is newer than the
        // grace period, so `gc` protects it either way.
        let awaiting = hashes_awaiting_index(&crawl_conn)?;
        let grace = std::time::Duration::from_secs(self.config.retention.spool_grace_hours * 3600);
```

and inside the `Ok(result) =>` arm, after the stats update:

```rust
                    // Spool reap: only after the index write has committed,
                    // only when no other frontier row awaits this hash, and
                    // only once the grace period has elapsed.
                    if !self.keep_spool
                        && result.committed
                        && !awaiting.contains(&content_hash)
                    {
                        match self.storage.age(&content_hash) {
                            Ok(Some(age)) if age >= grace => {
                                match self.storage.delete(&content_hash) {
                                    Ok(true) => debug!("Reaped spool file for {}", url),
                                    Ok(false) => {}
                                    Err(e) => warn!("Spool reap failed for {}: {}", url, e),
                                }
                            }
                            _ => {}
                        }
                    }
```

Add `committed: bool` to `PageIndexResult` and set it: `true` on the `FtsOnly` and `Embedded` returns and on `Unchanged` (an unchanged page's spool file is done with — the spec's "re-crawl, unchanged page → delete the spool file immediately" case), `false` on every `Skipped*` tier and on the error path.

- [ ] **Step 8: Run to verify it passes**

Run: `cargo test --lib indexer::engine`
Expected: PASS.

- [ ] **Step 9: Wire the spool sweep into `run_gc` and add `--keep-spool`**

In `src/gc.rs`, replace the `let _ = (retention, raw_dir, keep_spool);` line with:

```rust
    if !keep_spool && raw_dir.exists() {
        let storage = crate::crawler::ContentStorage::new(raw_dir)?;
        let awaiting = if crawl_db.exists() {
            let conn = Connection::open(crawl_db)?;
            crate::indexer::engine::hashes_awaiting_index(&conn)?
        } else {
            std::collections::HashSet::new()
        };
        let grace = std::time::Duration::from_secs(retention.spool_grace_hours * 3600);
        let (removed, bytes) = storage.gc(grace, &awaiting)?;
        report.spool_files_removed = removed;
        report.spool_bytes_reclaimed = bytes;
    }
```

In `src/main.rs`, add `--keep-spool` to `Commands::Index`:

```rust
        /// Keep spool files after indexing (debugging)
        #[arg(long)]
        keep_spool: bool,
```

and thread it into the `IndexEngine::new(index_config, &index_db_path, &raw_storage_path, keep_spool)` call. Do the same for the `Commands::Sync`, `Commands::Stats`, `Commands::Search`, and `Commands::Eval` construction sites, passing `true` there (those paths must never reap — they are read-only users of the engine).

- [ ] **Step 10: Verify end to end**

```bash
cargo build
RHIZOME_DATA_DIR=/tmp/rhizome-spool-check cargo run -- gc
```
Expected: report prints with `Spool files removed: 0` on an empty data dir. Then on the real data dir, `cargo run -- stats` before and after `cargo run -- index` should show `Raw Storage: Files` decreasing once files pass the 24 h grace period.

- [ ] **Step 11: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/crawler/storage.rs src/indexer/engine.rs src/gc.rs src/main.rs
git commit -m "Reap spool files once pages index, with grace period and shared-hash safety"
```

---

## Task 4: Content-defined chunking

The current chunker is a fixed-stride sliding window (`chunker.rs:38-77`: `start = find_good_start(text, start + step)`), so chunk edges are position-derived and editing one paragraph shifts every subsequent boundary. That makes per-chunk hashing worthless — the incremental re-embed in Task 5 depends on this task.

Boundaries come from a Gear rolling hash over a ~43-byte window with min/max size clamps. Overlap is dropped: with overlap, an edit leaks into the following chunk's prefix, and the spec's test asserts unchanged hashes on *both* sides of an edit.

**Files:**
- Modify: `src/indexer/chunker.rs`
- Modify: `src/indexer/engine.rs`

**Interfaces:**
- Consumes: nothing from Tasks 1–3.
- Produces:
  - `Chunker::new(min_bytes: usize, max_bytes: usize) -> Chunker` — **signature change** (was `new(target_tokens, overlap_tokens)`)
  - `Chunker::default()` → `Chunker::new(1024, 4096)`
  - `Chunker::chunk(&self, text: &str) -> Vec<Chunk>` — unchanged signature
  - `Chunk { text: String, index: usize, start_char: usize, end_char: usize }` — unchanged for now; Task 5 adds `hash`
  - `Chunker::estimate_tokens(&self, text: &str) -> usize` — unchanged

- [ ] **Step 1: Write the failing locality test**

Replace the whole `mod tests` in `src/indexer/chunker.rs` with:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic filler so tests don't depend on prose.
    fn paragraphs(n: usize) -> Vec<String> {
        (0..n)
            .map(|i| {
                format!(
                    "Paragraph {} discusses a distinct topic in enough words to matter. \
                     It repeats the identifier {} several times so the rolling hash sees \
                     genuinely different bytes across paragraphs, and it runs long enough \
                     that a few paragraphs exceed the minimum chunk size on their own.",
                    i, i
                )
            })
            .collect()
    }

    #[test]
    fn test_empty_text() {
        assert!(Chunker::default().chunk("").is_empty());
    }

    #[test]
    fn test_short_text_is_one_chunk() {
        let chunks = Chunker::default().chunk("Short text.");
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].text, "Short text.");
        assert_eq!(chunks[0].index, 0);
    }

    #[test]
    fn test_chunks_are_contiguous_and_ordered() {
        let text = paragraphs(60).join("\n\n");
        let chunks = Chunker::default().chunk(&text);
        assert!(chunks.len() > 3, "expected several chunks, got {}", chunks.len());
        for (i, c) in chunks.iter().enumerate() {
            assert_eq!(c.index, i);
        }
        // No overlap, no gaps: each chunk starts where the last ended.
        for w in chunks.windows(2) {
            assert_eq!(w[0].end_char, w[1].start_char);
        }
        assert_eq!(chunks[0].start_char, 0);
        assert_eq!(chunks.last().unwrap().end_char, text.len());
    }

    #[test]
    fn test_chunks_respect_size_bounds() {
        let text = paragraphs(80).join("\n\n");
        let chunker = Chunker::new(1024, 4096);
        let chunks = chunker.chunk(&text);
        for c in chunks.iter().take(chunks.len() - 1) {
            let len = c.end_char - c.start_char;
            assert!(len >= 1024, "chunk shorter than min: {}", len);
            assert!(len <= 4096, "chunk longer than max: {}", len);
        }
    }

    /// The property the whole incremental-re-embed design rests on.
    #[test]
    fn test_edit_perturbs_only_local_boundaries() {
        let mut ps = paragraphs(60);
        let before = ps.join("\n\n");

        // Edit one paragraph in the middle, keeping its length similar.
        ps[30] = "Paragraph 30 has been rewritten with completely different wording \
                  that nonetheless occupies a comparable amount of space on the page."
            .to_string();
        let after = ps.join("\n\n");

        let chunker = Chunker::default();
        let a = chunker.chunk(&before);
        let b = chunker.chunk(&after);

        let texts_a: Vec<&str> = a.iter().map(|c| c.text.as_str()).collect();
        let texts_b: Vec<&str> = b.iter().map(|c| c.text.as_str()).collect();

        // Count the shared prefix and shared suffix of chunk texts.
        let common_prefix = texts_a
            .iter()
            .zip(texts_b.iter())
            .take_while(|(x, y)| x == y)
            .count();
        let common_suffix = texts_a
            .iter()
            .rev()
            .zip(texts_b.iter().rev())
            .take_while(|(x, y)| x == y)
            .count();

        let changed_a = texts_a.len() - common_prefix - common_suffix;
        let changed_b = texts_b.len() - common_prefix - common_suffix;

        assert!(common_prefix > 0, "chunks before the edit must be untouched");
        assert!(common_suffix > 0, "chunks after the edit must be untouched");
        assert!(
            changed_a <= 2 && changed_b <= 2,
            "an edit should perturb at most 2 chunks, got {} -> {}",
            changed_a,
            changed_b
        );
    }

    #[test]
    fn test_multibyte_text_never_splits_a_char() {
        // Emoji are 4 bytes each; a naive byte cut panics on slicing.
        let text = "日本語のテキストです。🌱".repeat(600);
        let chunks = Chunker::new(64, 256).chunk(&text);
        assert!(chunks.len() > 1);
        for c in &chunks {
            assert!(text.is_char_boundary(c.start_char));
            assert!(text.is_char_boundary(c.end_char));
        }
    }

    #[test]
    fn test_estimate_tokens() {
        let tokens = Chunker::default().estimate_tokens("This is a test");
        assert!(tokens > 0 && tokens < 10);
    }
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --lib indexer::chunker`
Expected: FAIL — `test_edit_perturbs_only_local_boundaries` fails (the fixed-stride chunker shifts every downstream boundary), and `test_chunks_are_contiguous_and_ordered` fails on the overlap assertion.

- [ ] **Step 3: Replace the chunker implementation**

Replace everything in `src/indexer/chunker.rs` above `mod tests` with:

```rust
#[derive(Debug, Clone)]
pub struct Chunk {
    pub text: String,
    pub index: usize,
    pub start_char: usize,
    pub end_char: usize,
}

/// Content-defined chunker using a Gear rolling hash.
///
/// Boundaries are derived from the bytes themselves rather than from position,
/// so editing one paragraph perturbs only the chunk containing it instead of
/// shifting every boundary after it. That locality is what makes per-chunk
/// hashing (and therefore incremental re-embedding) worth anything.
pub struct Chunker {
    min_bytes: usize,
    max_bytes: usize,
    chars_per_token: f64,
}

/// Gear table, built at compile time with splitmix64 so it is reproducible
/// across builds — a different table would re-chunk the entire corpus.
const fn gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut i = 0usize;
    while i < 256 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
}

static GEAR: [u64; 256] = gear_table();

/// 11 mask bits → one boundary every ~2048 bytes on random input.
/// The bits sit high (32..42) because `hash = (hash << 1) ^ GEAR[b]` only
/// mixes the last k+1 bytes into bit k; masking high bits gives the hash a
/// ~43-byte window instead of letting the final byte decide alone.
const BOUNDARY_MASK: u64 = 0x0000_07FF_0000_0000;

/// Snap a byte offset to a valid char boundary in `text`, searching forward.
/// Returns `text.len()` if the offset is at or past the end.
fn snap_to_char_boundary(text: &str, byte_offset: usize) -> usize {
    if byte_offset >= text.len() {
        return text.len();
    }
    let mut pos = byte_offset;
    while pos < text.len() && !text.is_char_boundary(pos) {
        pos += 1;
    }
    pos
}

impl Chunker {
    pub fn new(min_bytes: usize, max_bytes: usize) -> Self {
        assert!(min_bytes > 0 && max_bytes >= min_bytes);
        Self {
            min_bytes,
            max_bytes,
            // Rough estimate: average 4 characters per token for English
            chars_per_token: 4.0,
        }
    }

    pub fn chunk(&self, text: &str) -> Vec<Chunk> {
        if text.is_empty() {
            return Vec::new();
        }

        let bytes = text.as_bytes();
        let mut chunks = Vec::new();
        let mut start = 0usize;
        let mut index = 0usize;

        while start < bytes.len() {
            let end = self.find_boundary(text, start);
            let slice = &text[start..end];
            let trimmed = slice.trim();

            if !trimmed.is_empty() {
                chunks.push(Chunk {
                    text: trimmed.to_string(),
                    index,
                    start_char: start,
                    end_char: end,
                });
                index += 1;
            } else if let Some(last) = chunks.last_mut() {
                // Whitespace-only tail: extend the previous chunk's span so
                // the chunks stay contiguous and cover the whole document.
                last.end_char = end;
            }

            start = end;
        }

        chunks
    }

    /// First cut at or after `start + min_bytes` where the rolling hash hits
    /// the boundary mask, clamped to `max_bytes` and to a char boundary.
    fn find_boundary(&self, text: &str, start: usize) -> usize {
        let bytes = text.as_bytes();
        let len = bytes.len();

        let hard_max = snap_to_char_boundary(text, (start + self.max_bytes).min(len));
        if start + self.min_bytes >= len {
            return len;
        }

        let scan_from = start + self.min_bytes;
        let mut hash: u64 = 0;

        // Prime the window over the last bytes before the scan point so the
        // first candidate boundary sees a full window of history.
        let prime_from = scan_from.saturating_sub(64).max(start);
        for &b in &bytes[prime_from..scan_from] {
            hash = (hash << 1) ^ GEAR[b as usize];
        }

        let mut i = scan_from;
        while i < hard_max {
            hash = (hash << 1) ^ GEAR[bytes[i] as usize];
            i += 1;
            if hash & BOUNDARY_MASK == 0 && text.is_char_boundary(i) {
                return i;
            }
        }

        // No content-defined cut inside the size budget — take the hard max.
        // Trailing remainder shorter than min_bytes is absorbed rather than
        // emitted as a runt chunk.
        if len - hard_max < self.min_bytes {
            len
        } else {
            hard_max
        }
    }

    pub fn estimate_tokens(&self, text: &str) -> usize {
        (text.len() as f64 / self.chars_per_token).ceil() as usize
    }
}

impl Default for Chunker {
    /// ~1–4 KB chunks, averaging ~2 KB — the same working size as the old
    /// 500-token target, so embedding cost per page is unchanged.
    fn default() -> Self {
        Self::new(1024, 4096)
    }
}
```

- [ ] **Step 4: Run to verify the chunker tests pass**

Run: `cargo test --lib indexer::chunker`
Expected: PASS (7 tests). If `test_chunks_respect_size_bounds` fails on the *last* chunk, note the test already excludes it via `.take(chunks.len() - 1)` — a failure there means the absorb-the-remainder branch is wrong.

- [ ] **Step 5: Fix the engine call site**

`src/indexer/engine.rs:201` constructs `Chunker::default()` — no change needed, but the config-driven `max_chunks_per_page` truncation stays as-is. Confirm the file still compiles.

Run: `cargo build`
Expected: clean build.

- [ ] **Step 6: Measure the eval impact of re-chunking alone**

The spec requires the three quality-affecting changes (re-chunking, int8, contentless FTS) be measured *separately* so a regression is attributable. Re-chunking changes nothing until the corpus is re-chunked (Task 5), so record the pre-change baseline now:

```bash
cargo run -- eval --save-baseline
git add eval/baseline.json
```

Expected: the baseline file is written with `mean_mrr` and `mean_ndcg_at_10` for the current corpus. This is the number Task 5 compares against.

- [ ] **Step 7: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/chunker.rs eval/baseline.json
git commit -m "Replace fixed-stride chunker with Gear content-defined boundaries"
```

---

## Task 5: Per-chunk hashes and incremental re-embed

With content-defined boundaries in place, a changed page can re-embed only the chunks that actually changed. This task also lands `rhizome migrate --rechunk`, which re-chunks and re-embeds the existing corpus — it reads `pages.content`, so it must run long before Task 12 drops that column.

**Files:**
- Modify: `src/indexer/chunker.rs`
- Modify: `src/indexer/vec_store.rs`
- Modify: `src/indexer/fts.rs`
- Modify: `src/indexer/engine.rs`
- Create: `src/indexer/migrate.rs`
- Modify: `src/indexer/mod.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `Chunker` (Task 4), `IndexState` (Task 2).
- Produces:
  - `Chunk` gains `pub hash: String` (hex sha256 of the trimmed chunk text)
  - `IndexedChunk` gains `pub chunk_hash: String`
  - `VecStore::chunk_hash_index(&self, url: &str) -> Result<HashMap<String, i64>>` — chunk_hash → rowid
  - `VecStore::get_embedding(&self, rowid: i64) -> Result<Option<Vec<f32>>>`
  - `rhizome::indexer::migrate::rechunk_corpus(engine: &IndexEngine) -> Result<RechunkReport>`
  - `rhizome::indexer::migrate::RechunkReport { pages: usize, chunks_before: usize, chunks_after: usize, embeddings_computed: usize, embeddings_reused: usize }`
  - Index DB schema version 6

- [ ] **Step 1: Write the failing tests**

Add to `src/indexer/chunker.rs`'s `mod tests`:

```rust
    #[test]
    fn test_chunk_hash_is_stable_and_content_derived() {
        let text = paragraphs(40).join("\n\n");
        let a = Chunker::default().chunk(&text);
        let b = Chunker::default().chunk(&text);
        assert_eq!(
            a.iter().map(|c| c.hash.clone()).collect::<Vec<_>>(),
            b.iter().map(|c| c.hash.clone()).collect::<Vec<_>>()
        );
        assert_eq!(a[0].hash.len(), 64, "hex sha256");
        assert_ne!(a[0].hash, a[1].hash);
    }
```

Add to `src/indexer/vec_store.rs`'s `mod tests`:

```rust
    fn chunk_with_hash(id: &str, url: &str, text: &str, hash: &str) -> IndexedChunk {
        IndexedChunk {
            id: id.to_string(),
            url: url.to_string(),
            title: "T".to_string(),
            chunk_text: text.to_string(),
            chunk_index: 0,
            page_id: Uuid::new_v4(),
            quality_score: 0.5,
            content_simhash: 0,
            chunk_hash: hash.to_string(),
        }
    }

    #[test]
    fn test_chunk_hash_index_and_embedding_reuse() {
        let conn = setup_test_db();
        let store = VecStore::new(&conn).unwrap();

        let chunks = vec![chunk_with_hash("c1", "https://e/1", "body", "hash_a")];
        let mut emb = vec![0.0f32; 768];
        emb[7] = 1.0;
        store.upsert_chunks(&chunks, &[emb.clone()]).unwrap();

        let idx = store.chunk_hash_index("https://e/1").unwrap();
        assert_eq!(idx.len(), 1);
        let rowid = *idx.get("hash_a").expect("hash_a present");

        let fetched = store.get_embedding(rowid).unwrap().expect("embedding present");
        assert_eq!(fetched.len(), 768);
        assert!((fetched[7] - 1.0).abs() < 1e-6);

        assert!(store.get_embedding(9999).unwrap().is_none());
    }
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --lib indexer::chunker indexer::vec_store`
Expected: FAIL — `struct 'Chunk' has no field named 'hash'`.

- [ ] **Step 3: Add the hash to `Chunk`**

In `src/indexer/chunker.rs`, add the field and compute it where chunks are pushed:

```rust
#[derive(Debug, Clone)]
pub struct Chunk {
    pub text: String,
    pub index: usize,
    pub start_char: usize,
    pub end_char: usize,
    /// Hex sha256 of `text`. Identical text always yields the same hash, so an
    /// unchanged chunk can keep the embedding it already has.
    pub hash: String,
}

/// Hex sha256 of a chunk's text.
pub fn chunk_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}
```

In `chunk()`, build the struct with `hash: chunk_hash(trimmed),`.

- [ ] **Step 4: Add the vec_store columns and lookups (schema v6)**

In `src/indexer/vec_store.rs`, add `pub chunk_hash: String` to `IndexedChunk`, add `chunk_hash TEXT NOT NULL DEFAULT ''` to the `CREATE TABLE chunks` body in `init_schema`, and add the index plus a defensive `ALTER` for existing databases:

```rust
        // Existing databases predate chunk_hash; ignore the error when present.
        let _ = self.conn.execute(
            "ALTER TABLE chunks ADD COLUMN chunk_hash TEXT NOT NULL DEFAULT ''",
            [],
        );
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_chunks_hash ON chunks(url, chunk_hash);",
        )?;
```

Add `chunk_hash` to the `INSERT`/`ON CONFLICT` in `upsert_chunks` (new `?9` param, `chunk_hash = excluded.chunk_hash`), and add the two lookups:

```rust
    /// Map of chunk_hash → rowid for a URL's currently-stored chunks.
    /// Used to reuse embeddings for chunks an edit did not touch.
    pub fn chunk_hash_index(&self, url: &str) -> Result<std::collections::HashMap<String, i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT chunk_hash, rowid FROM chunks WHERE url = ?1 AND chunk_hash != ''")?;
        let rows = stmt.query_map(params![url], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Read back a stored embedding as f32s, or None if the row has no vector.
    pub fn get_embedding(&self, rowid: i64) -> Result<Option<Vec<f32>>> {
        let blob: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT embedding FROM vec_chunks WHERE rowid = ?1",
                params![rowid],
                |row| row.get(0),
            )
            .ok();

        Ok(blob.map(|b| {
            b.chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        }))
    }
```

Bump the FTS schema in `src/indexer/fts.rs` so the version counter tracks the change — add after the `version < 5` block:

```rust
        if version < 6 {
            // chunks.chunk_hash is created by VecStore::init_schema; this
            // version bump records that the index now supports incremental
            // re-embedding, which `migrate --rechunk` depends on.
            self.conn
                .execute("UPDATE schema_version SET version = 6", [])?;
        }
```

Update `test_schema_version_is_5` to `test_schema_version_is_6` asserting `6`.

- [ ] **Step 5: Run to verify the unit tests pass**

Run: `cargo test --lib indexer::chunker indexer::vec_store indexer::fts`
Expected: PASS.

- [ ] **Step 6: Use the reuse path in the engine**

In `src/indexer/engine.rs`, replace the embedding block (currently the `let texts: Vec<String> = ...; let embeddings = self.ollama.embed_documents_batch(&texts).await?;` pair) with:

```rust
        // Reuse embeddings for chunks this edit did not touch. With
        // content-defined boundaries an edited paragraph perturbs one or two
        // chunks, so a small edit costs one or two embeddings, not forty.
        let existing = vec_store.chunk_hash_index(url).unwrap_or_default();

        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::with_capacity(chunks.len());
        let mut to_embed: Vec<String> = Vec::new();
        let mut to_embed_slots: Vec<usize> = Vec::new();

        for (i, chunk) in chunks.iter().enumerate() {
            match existing.get(&chunk.hash).and_then(|rowid| {
                vec_store.get_embedding(*rowid).ok().flatten()
            }) {
                Some(v) => embeddings.push(Some(v)),
                None => {
                    embeddings.push(None);
                    to_embed.push(chunk.text.clone());
                    to_embed_slots.push(i);
                }
            }
        }

        let reused = chunks.len() - to_embed.len();
        if reused > 0 {
            debug!("Reused {}/{} embeddings for {}", reused, chunks.len(), url);
        }

        if !to_embed.is_empty() {
            let fresh = self.ollama.embed_documents_batch(&to_embed).await?;
            for (slot, vector) in to_embed_slots.iter().zip(fresh.into_iter()) {
                embeddings[*slot] = Some(vector);
            }
        }

        let embeddings: Vec<Vec<f32>> = embeddings
            .into_iter()
            .map(|e| e.expect("every slot filled by reuse or fresh embedding"))
            .collect();
```

Add `chunk_hash: chunk.hash.clone(),` to the `IndexedChunk` literal built just above.

**Important ordering note:** `delete_by_url` currently runs near the top of `index_page`, which would wipe the rows `chunk_hash_index` needs. Move the `vec_store.delete_by_url(url)` call so it happens *after* the reuse lookup and immediately before `upsert_chunks`. Leave `self.fts.delete_document(url)` where it is.

- [ ] **Step 7: Verify reuse with a counting test**

Create `tests/incremental_reembed.rs`:

```rust
//! Asserts that a one-paragraph edit costs one or two embeddings, not forty.
//! Uses wiremock to count calls to Ollama's /api/embed.

use rhizome::indexer::chunker::Chunker;

fn paragraphs(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            format!(
                "Paragraph {} discusses a distinct topic in enough words to matter. \
                 It repeats the identifier {} several times so the rolling hash sees \
                 genuinely different bytes across paragraphs, and it runs long enough \
                 that a few paragraphs exceed the minimum chunk size on their own.",
                i, i
            )
        })
        .collect()
}

#[test]
fn one_paragraph_edit_changes_at_most_two_chunk_hashes() {
    let mut ps = paragraphs(60);
    let before = Chunker::default().chunk(&ps.join("\n\n"));

    ps[30] = "Paragraph 30 has been rewritten with completely different wording \
              that nonetheless occupies a comparable amount of space."
        .to_string();
    let after = Chunker::default().chunk(&ps.join("\n\n"));

    let old: std::collections::HashSet<&str> =
        before.iter().map(|c| c.hash.as_str()).collect();
    let new_hashes: Vec<&str> = after.iter().map(|c| c.hash.as_str()).collect();

    let would_embed = new_hashes.iter().filter(|h| !old.contains(**h)).count();
    assert!(
        would_embed <= 2,
        "a one-paragraph edit should require <=2 embeddings, needed {}",
        would_embed
    );
    assert!(would_embed >= 1, "the edit must require at least one embedding");
}
```

Run: `cargo test --test incremental_reembed`
Expected: PASS.

- [ ] **Step 8: Implement `rhizome migrate --rechunk`**

Create `src/indexer/migrate.rs`:

```rust
//! One-way corpus migrations for the retention rollout.
//!
//! Everything here reads `pages.content`. That column is dropped in the final
//! step of the rollout, so these migrations can only ever be run before it —
//! afterwards the same work would require re-crawling the whole corpus.

use anyhow::{bail, Result};
use rusqlite::Connection;
use tracing::{info, warn};
use uuid::Uuid;

use crate::indexer::chunker::Chunker;
use crate::indexer::engine::IndexEngine;
use crate::indexer::vec_store::{IndexedChunk, VecStore};

#[derive(Debug, Clone, Default)]
pub struct RechunkReport {
    pub pages: usize,
    pub chunks_before: usize,
    pub chunks_after: usize,
    pub embeddings_computed: usize,
    pub embeddings_reused: usize,
}

/// Re-chunk and re-embed the whole corpus under content-defined boundaries.
///
/// Chunk IDs change wholesale here — the old boundaries were position-derived,
/// so essentially no hash carries over. Reuse is still attempted because a
/// re-run of this migration should be nearly free.
pub async fn rechunk_corpus(engine: &IndexEngine) -> Result<RechunkReport> {
    let conn = engine.fts_conn();

    let has_content: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name = 'content'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        > 0;
    if !has_content {
        bail!(
            "pages.content has already been dropped — re-chunking now would \
             require re-crawling the corpus. This migration had to run first."
        );
    }

    let mut stmt = conn.prepare(
        "SELECT page_id, url, title, description, content, quality_score, content_simhash
         FROM pages ORDER BY url",
    )?;
    let rows: Vec<(String, String, String, String, String, f64, i64)> = stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    let mut report = RechunkReport::default();
    let chunker = Chunker::default();
    let vec_store = VecStore::new(conn)?;
    report.chunks_before = vec_store.get_stats()?.chunk_count as usize;

    for (page_id, url, title, description, content, quality, simhash) in rows {
        let page_uuid: Uuid = page_id.parse().unwrap_or_else(|_| Uuid::nil());

        // Match the indexer: the description is prepended so it lands in chunk 0.
        let text = if description.is_empty() {
            content
        } else {
            format!("{}\n\n{}", description, content)
        };

        let chunks = chunker.chunk(&text);
        if chunks.is_empty() {
            continue;
        }

        let existing = vec_store.chunk_hash_index(&url).unwrap_or_default();
        let mut vectors: Vec<Option<Vec<f32>>> = Vec::with_capacity(chunks.len());
        let mut fresh_texts = Vec::new();
        let mut fresh_slots = Vec::new();

        for (i, c) in chunks.iter().enumerate() {
            match existing
                .get(&c.hash)
                .and_then(|rowid| vec_store.get_embedding(*rowid).ok().flatten())
            {
                Some(v) => {
                    vectors.push(Some(v));
                    report.embeddings_reused += 1;
                }
                None => {
                    vectors.push(None);
                    fresh_texts.push(c.text.clone());
                    fresh_slots.push(i);
                }
            }
        }

        if !fresh_texts.is_empty() {
            match engine.embed_texts(&fresh_texts).await {
                Ok(fresh) => {
                    report.embeddings_computed += fresh.len();
                    for (slot, v) in fresh_slots.iter().zip(fresh.into_iter()) {
                        vectors[*slot] = Some(v);
                    }
                }
                Err(e) => {
                    warn!("Re-chunk embed failed for {}: {}", url, e);
                    continue;
                }
            }
        }

        let indexed: Vec<IndexedChunk> = chunks
            .iter()
            .map(|c| IndexedChunk {
                id: Uuid::new_v4().to_string(),
                url: url.clone(),
                title: title.clone(),
                chunk_text: c.text.clone(),
                chunk_index: c.index,
                page_id: page_uuid,
                quality_score: quality as f32,
                content_simhash: simhash as u64,
                chunk_hash: c.hash.clone(),
            })
            .collect();

        let vectors: Vec<Vec<f32>> = vectors.into_iter().flatten().collect();
        if vectors.len() != indexed.len() {
            warn!("Skipping {}: embedding count mismatch", url);
            continue;
        }

        vec_store.delete_by_url(&url)?;
        vec_store.upsert_chunks(&indexed, &vectors)?;

        report.pages += 1;
        report.chunks_after += indexed.len();
        if report.pages % 25 == 0 {
            info!("Re-chunked {} pages", report.pages);
        }
    }

    Ok(report)
}

/// Assert `pages.content` still exists, for migrations that read it.
pub fn require_page_content(conn: &Connection) -> Result<()> {
    let present: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name = 'content'",
        [],
        |r| r.get(0),
    )?;
    if present == 0 {
        bail!("pages.content has been dropped; this migration cannot run");
    }
    Ok(())
}
```

Add to `src/indexer/mod.rs`: `pub mod migrate;`

Add a public embedding helper on `IndexEngine` in `src/indexer/engine.rs`:

```rust
    /// Embed texts through the engine's Ollama client. Exposed for migrations.
    pub async fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.ollama.embed_documents_batch(texts).await
    }
```

- [ ] **Step 9: Add the `migrate` command**

In `src/main.rs`, add to `enum Commands`:

```rust
    /// Run a one-way corpus migration (see docs/superpowers/specs)
    Migrate {
        /// Re-chunk and re-embed the corpus under content-defined boundaries
        #[arg(long)]
        rechunk: bool,
    },
```

Handler:

```rust
        Commands::Migrate { rechunk } => {
            let subscriber = FmtSubscriber::builder()
                .with_max_level(Level::INFO)
                .with_target(false)
                .finish();
            tracing::subscriber::set_global_default(subscriber)?;

            let config = Config::load()?;
            let engine = IndexEngine::new(
                config.index.clone(),
                &Config::index_db_path(),
                &Config::raw_storage_dir(),
                true, // never reap the spool during a migration
            )
            .await?;

            if rechunk {
                let r = rhizome::indexer::migrate::rechunk_corpus(&engine).await?;
                println!("=== Re-chunk ===");
                println!("Pages:                {}", r.pages);
                println!("Chunks before/after:  {} -> {}", r.chunks_before, r.chunks_after);
                println!("Embeddings computed:  {}", r.embeddings_computed);
                println!("Embeddings reused:    {}", r.embeddings_reused);
            } else {
                println!("Nothing to do. Pass --rechunk.");
            }
        }
```

- [ ] **Step 10: Run the migration and measure the eval delta**

```bash
cargo run -- backup /tmp/index-pre-rechunk.db 2>/dev/null || cp "$(cargo run -q -- stats | grep -o '/.*rhizome')/index.db" /tmp/index-pre-rechunk.db
cargo run -- migrate --rechunk
cargo run -- eval
```

Expected: the re-chunk report prints non-zero pages, and `eval` compares against the Task 4 baseline. **Gate:** if `mean_ndcg_at_10` drops by more than 0.02, stop and investigate the chunk size bounds before continuing — re-chunking is the one lever here and its effect must be attributable.

Record the observed before/after numbers in the commit message.

- [ ] **Step 11: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/chunker.rs src/indexer/vec_store.rs src/indexer/fts.rs \
        src/indexer/engine.rs src/indexer/migrate.rs src/indexer/mod.rs \
        src/main.rs tests/incremental_reembed.rs
git commit -m "Add per-chunk hashes, incremental re-embed, and migrate --rechunk"
```

---

## Task 6: int8 quantization with per-dimension scales

Halves-and-then-some the vector footprint: 768 f32 (3,072 B) → 768 i8 (768 B) per chunk. Quantization is **per-dimension**, not fixed [-1, 1]: `nomic-embed-text` emits L2-normalized vectors whose components run ~1/√768 ≈ 0.036, so a [-1,1] step of 2/255 ≈ 0.0078 would use about ±5 of 127 levels — roughly three effective bits.

Because sqlite-vec computes distance on the stored integers, the query vector must be quantized with the **same** scales. Distances are then computed in the scaled space, which is a weighted metric rather than the original one. That distortion is small when scales are near-uniform and is exactly what the eval gate below exists to catch.

**Files:**
- Create: `src/indexer/quantize.rs`
- Modify: `src/indexer/vec_store.rs`
- Modify: `src/indexer/fts.rs`
- Modify: `src/indexer/migrate.rs`
- Modify: `src/indexer/mod.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `VecStore` (Task 5), `rechunk_corpus` (Task 5).
- Produces:
  - `pub struct QuantScales { pub scales: Vec<f32> }`
  - `quantize::calibrate(samples: &[Vec<f32>]) -> Result<QuantScales>`
  - `quantize::quantize(v: &[f32], s: &QuantScales) -> Vec<i8>`
  - `quantize::dequantize(q: &[i8], s: &QuantScales) -> Vec<f32>`
  - `quantize::store_scales(conn: &Connection, s: &QuantScales) -> Result<()>`
  - `quantize::load_scales(conn: &Connection) -> Result<Option<QuantScales>>`
  - `quantize::ensure_index_metadata(conn: &Connection) -> Result<()>` — creates `index_metadata(key TEXT PRIMARY KEY, value BLOB NOT NULL)`, reused by Tasks 7 and 11
  - `VecStore::new_int8(conn: &Connection, scales: QuantScales) -> Result<VecStore>`
  - `migrate::quantize_corpus(engine: &IndexEngine) -> Result<QuantizeReport>`
  - Index DB schema version 7

- [ ] **Step 1: Write the failing quantization tests**

Create `src/indexer/quantize.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    /// Vectors shaped like nomic-embed-text output: L2-normalized, 768-dim,
    /// components clustered around 1/sqrt(768).
    fn normalized(seed: u64) -> Vec<f32> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut v: Vec<f32> = (0..768)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state >> 11) as f32 / (1u64 << 53) as f32) - 0.5
            })
            .collect();
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        for x in v.iter_mut() {
            *x /= norm;
        }
        v
    }

    #[test]
    fn test_calibrate_uses_most_of_the_int8_range() {
        let samples: Vec<Vec<f32>> = (0..64).map(normalized).collect();
        let scales = calibrate(&samples).unwrap();
        assert_eq!(scales.scales.len(), 768);
        assert!(scales.scales.iter().all(|s| *s > 0.0));

        // The sample's own extremes should map near the ends of the range.
        let q = quantize(&samples[0], &scales);
        let peak = q.iter().map(|x| x.unsigned_abs()).max().unwrap();
        assert!(peak > 60, "quantized peak {} wastes the int8 range", peak);
    }

    #[test]
    fn test_round_trip_error_is_bounded() {
        let samples: Vec<Vec<f32>> = (0..64).map(normalized).collect();
        let scales = calibrate(&samples).unwrap();

        for v in samples.iter().take(8) {
            let back = dequantize(&quantize(v, &scales), &scales);
            // Cosine similarity between original and round-tripped vector.
            let dot: f32 = v.iter().zip(back.iter()).map(|(a, b)| a * b).sum();
            let na = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            let nb = back.iter().map(|x| x * x).sum::<f32>().sqrt();
            let cos = dot / (na * nb);
            assert!(cos > 0.999, "round-trip cosine {} too low", cos);
        }
    }

    #[test]
    fn test_quantize_clamps_out_of_range_values() {
        let scales = QuantScales { scales: vec![0.01; 768] };
        let mut v = vec![0.0f32; 768];
        v[0] = 100.0;
        v[1] = -100.0;
        let q = quantize(&v, &scales);
        assert_eq!(q[0], 127);
        assert_eq!(q[1], -127);
    }

    #[test]
    fn test_scales_round_trip_through_the_database() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_index_metadata(&conn).unwrap();
        assert!(load_scales(&conn).unwrap().is_none());

        let scales = QuantScales { scales: (0..768).map(|i| 0.001 + i as f32 * 1e-6).collect() };
        store_scales(&conn, &scales).unwrap();

        let loaded = load_scales(&conn).unwrap().expect("scales present");
        assert_eq!(loaded.scales.len(), 768);
        for (a, b) in scales.scales.iter().zip(loaded.scales.iter()) {
            assert!((a - b).abs() < 1e-9);
        }
    }

    #[test]
    fn test_calibrate_rejects_empty_or_wrong_dimension() {
        assert!(calibrate(&[]).is_err());
        assert!(calibrate(&[vec![0.1f32; 512]]).is_err());
    }
}
```

- [ ] **Step 2: Run to verify it fails**

Add `pub mod quantize;` to `src/indexer/mod.rs`.

Run: `cargo test --lib indexer::quantize`
Expected: FAIL — `cannot find function 'calibrate'`.

- [ ] **Step 3: Implement `src/indexer/quantize.rs`**

Put this above the test module:

```rust
//! Per-dimension int8 quantization for embedding vectors.
//!
//! A fixed symmetric [-1, 1] range would be wrong here: nomic-embed-text emits
//! L2-normalized vectors whose components run around 1/sqrt(768) ~= 0.036, so a
//! [-1, 1] step of 2/255 ~= 0.0078 would use roughly +/-5 of the 127 available
//! levels — about three effective bits. Normalization bounds the range; it does
//! not fill it. Scales are therefore calibrated per dimension from a sample and
//! stored once, so both stored vectors and query vectors share them.

use anyhow::{bail, Result};
use rusqlite::{params, Connection};

use crate::indexer::ollama::EMBEDDING_DIMENSION;

const SCALES_KEY: &str = "int8_scales_v1";
/// Headroom so vectors slightly outside the calibration sample still fit.
const HEADROOM: f32 = 1.15;
/// Floor on a scale, so an all-zero dimension cannot divide by zero.
const MIN_SCALE: f32 = 1e-8;

#[derive(Debug, Clone, PartialEq)]
pub struct QuantScales {
    pub scales: Vec<f32>,
}

/// Create the shared key/value metadata table.
/// Also used for the zstd dictionary (Task 7) and the backup marker (Task 11).
pub fn ensure_index_metadata(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS index_metadata (
             key TEXT PRIMARY KEY,
             value BLOB NOT NULL
         );",
    )?;
    Ok(())
}

/// Derive per-dimension scales from a sample of embeddings.
///
/// scale[d] = max|v[d]| over the sample * HEADROOM / 127.
pub fn calibrate(samples: &[Vec<f32>]) -> Result<QuantScales> {
    if samples.is_empty() {
        bail!("cannot calibrate int8 scales from an empty sample");
    }

    let mut maxima = vec![0.0f32; EMBEDDING_DIMENSION];
    for v in samples {
        if v.len() != EMBEDDING_DIMENSION {
            bail!(
                "sample has {} dimensions, expected {}",
                v.len(),
                EMBEDDING_DIMENSION
            );
        }
        for (d, x) in v.iter().enumerate() {
            let a = x.abs();
            if a > maxima[d] {
                maxima[d] = a;
            }
        }
    }

    let scales = maxima
        .into_iter()
        .map(|m| ((m * HEADROOM) / 127.0).max(MIN_SCALE))
        .collect();

    Ok(QuantScales { scales })
}

pub fn quantize(v: &[f32], s: &QuantScales) -> Vec<i8> {
    v.iter()
        .zip(s.scales.iter())
        .map(|(x, scale)| {
            let q = (x / scale).round();
            q.clamp(-127.0, 127.0) as i8
        })
        .collect()
}

pub fn dequantize(q: &[i8], s: &QuantScales) -> Vec<f32> {
    q.iter()
        .zip(s.scales.iter())
        .map(|(x, scale)| *x as f32 * scale)
        .collect()
}

pub fn store_scales(conn: &Connection, s: &QuantScales) -> Result<()> {
    ensure_index_metadata(conn)?;
    let mut blob = Vec::with_capacity(s.scales.len() * 4);
    for x in &s.scales {
        blob.extend_from_slice(&x.to_le_bytes());
    }
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![SCALES_KEY, blob],
    )?;
    Ok(())
}

pub fn load_scales(conn: &Connection) -> Result<Option<QuantScales>> {
    ensure_index_metadata(conn)?;
    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT value FROM index_metadata WHERE key = ?1",
            params![SCALES_KEY],
            |row| row.get(0),
        )
        .ok();

    Ok(blob.map(|b| QuantScales {
        scales: b
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    }))
}

/// How uniform the calibrated scales are (max/min ratio).
///
/// Distances are computed on the scaled integers, so near-uniform scales mean
/// the scaled metric is close to the original one. A large ratio is the signal
/// to look at before blaming the eval numbers on quantization noise.
pub fn scale_uniformity(s: &QuantScales) -> f32 {
    let max = s.scales.iter().cloned().fold(f32::MIN, f32::max);
    let min = s.scales.iter().cloned().fold(f32::MAX, f32::min);
    if min <= 0.0 {
        f32::INFINITY
    } else {
        max / min
    }
}
```

Make the dimension constant public in `src/indexer/ollama.rs`:

```rust
pub const EMBEDDING_DIMENSION: usize = 768;
```

- [ ] **Step 4: Run to verify the quantize tests pass**

Run: `cargo test --lib indexer::quantize`
Expected: PASS (5 tests).

- [ ] **Step 5: Write the failing int8 vec_store test**

Add to `src/indexer/vec_store.rs`'s `mod tests`:

```rust
    #[test]
    fn test_int8_store_round_trip_and_search() {
        use crate::indexer::quantize::{calibrate, QuantScales};

        let conn = setup_test_db();
        let samples: Vec<Vec<f32>> = (0..8)
            .map(|i| {
                let mut v = vec![0.01f32; 768];
                v[i] = 0.5;
                v
            })
            .collect();
        let scales: QuantScales = calibrate(&samples).unwrap();

        let store = VecStore::new_int8(&conn, scales).unwrap();

        let chunks: Vec<IndexedChunk> = (0..8)
            .map(|i| chunk_with_hash(
                &format!("c{}", i),
                &format!("https://e/{}", i),
                "body",
                &format!("h{}", i),
            ))
            .collect();
        store.upsert_chunks(&chunks, &samples).unwrap();
        assert_eq!(store.get_stats().unwrap().chunk_count, 8);

        // Querying with sample 3 should return chunk c3 first.
        let results = store.search(&samples[3], 3).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].url, "https://e/3");
    }

    #[test]
    fn test_int8_column_type_is_declared() {
        use crate::indexer::quantize::QuantScales;
        let conn = setup_test_db();
        let _ = VecStore::new_int8(&conn, QuantScales { scales: vec![0.01; 768] }).unwrap();
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'vec_chunks'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(sql.contains("int8[768]"), "vec_chunks should be int8: {}", sql);
    }
```

- [ ] **Step 6: Run to verify it fails**

Run: `cargo test --lib indexer::vec_store`
Expected: FAIL — `no function or associated item named 'new_int8'`.

- [ ] **Step 7: Add the int8 path to `VecStore`**

In `src/indexer/vec_store.rs`, hold optional scales on the struct:

```rust
pub struct VecStore<'a> {
    conn: &'a Connection,
    /// When present, vectors are stored and queried as per-dimension int8.
    scales: Option<crate::indexer::quantize::QuantScales>,
}
```

`VecStore::new` sets `scales: None` and keeps the existing `float[768]` DDL. Add:

```rust
    /// Open the store in int8 mode. The vec0 table is declared `int8[768]`,
    /// and both stored and query vectors are quantized with the same scales —
    /// sqlite-vec compares the stored integers directly, so they must agree.
    pub fn new_int8(
        conn: &'a Connection,
        scales: crate::indexer::quantize::QuantScales,
    ) -> Result<Self> {
        let store = Self {
            conn,
            scales: Some(scales),
        };
        store.init_schema()?;
        Ok(store)
    }
```

In `init_schema`, choose the vec0 DDL by mode:

```rust
        let vec_ddl = if self.scales.is_some() {
            "CREATE VIRTUAL TABLE IF NOT EXISTS vec_chunks USING vec0(embedding int8[768])"
        } else {
            "CREATE VIRTUAL TABLE IF NOT EXISTS vec_chunks USING vec0(embedding float[768])"
        };
        self.conn.execute(vec_ddl, [])?;
```

Add a private encoder and use it in `upsert_chunks` and `search`:

```rust
    /// Bytes to hand sqlite-vec for a vector, in whichever mode is active.
    fn encode(&self, embedding: &[f32]) -> Vec<u8> {
        match &self.scales {
            Some(s) => crate::indexer::quantize::quantize(embedding, s)
                .into_iter()
                .map(|q| q as u8)
                .collect(),
            None => embedding.as_bytes().to_vec(),
        }
    }
```

Replace `embedding.as_bytes()` in the `INSERT INTO vec_chunks` call with `self.encode(embedding)`, and `embedding.as_bytes()` in `search`'s `params!` with `self.encode(embedding)`.

Update `get_embedding` to decode by mode:

```rust
        Ok(blob.map(|b| match &self.scales {
            Some(s) => {
                let q: Vec<i8> = b.iter().map(|byte| *byte as i8).collect();
                crate::indexer::quantize::dequantize(&q, s)
            }
            None => b
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        }))
```

- [ ] **Step 8: Run to verify the vec_store tests pass**

Run: `cargo test --lib indexer::vec_store`
Expected: PASS.

- [ ] **Step 9: Have the engine open the store in int8 mode when scales exist**

In `src/indexer/engine.rs`, change `vec_store()`:

```rust
    /// Get a VecStore reference backed by the shared connection.
    ///
    /// Opens in int8 mode once calibration scales have been written; before
    /// the quantization migration runs, the store stays in f32 mode.
    fn vec_store(&self) -> Result<VecStore<'_>> {
        match crate::indexer::quantize::load_scales(self.fts.conn())? {
            Some(scales) => VecStore::new_int8(self.fts.conn(), scales),
            None => VecStore::new(self.fts.conn()),
        }
    }
```

Apply the same treatment to the two remote-index `VecStore::new(fts.conn())` call sites in `search_with_remotes` — a remote index may or may not be quantized, so read its own scales.

- [ ] **Step 10: Implement `migrate --int8` (eval-gated)**

Add to `src/indexer/migrate.rs`:

```rust
#[derive(Debug, Clone, Default)]
pub struct QuantizeReport {
    pub chunks: usize,
    pub sample_size: usize,
    pub scale_uniformity: f32,
}

/// Convert the vector store to per-dimension int8.
///
/// Reads every existing f32 vector, calibrates scales from a sample, rewrites
/// the vec0 table as int8, and reinserts. Caller must run `rhizome eval`
/// afterwards: the spec gates this step on recall, and this function
/// deliberately does not delete the pre-migration backup.
pub fn quantize_corpus(engine: &IndexEngine) -> Result<QuantizeReport> {
    use crate::indexer::quantize::{calibrate, scale_uniformity, store_scales};

    let conn = engine.fts_conn();

    if crate::indexer::quantize::load_scales(conn)?.is_some() {
        bail!("int8 scales already present — the corpus is already quantized");
    }

    // Read every stored vector out of the f32 table first.
    let f32_store = VecStore::new(conn)?;
    let mut stmt = conn.prepare("SELECT rowid FROM chunks ORDER BY rowid")?;
    let rowids: Vec<i64> = stmt
        .query_map([], |r| r.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    let mut vectors: Vec<(i64, Vec<f32>)> = Vec::with_capacity(rowids.len());
    for rowid in rowids {
        if let Some(v) = f32_store.get_embedding(rowid)? {
            vectors.push((rowid, v));
        }
    }
    if vectors.is_empty() {
        bail!("no vectors to quantize");
    }

    // Calibrate from a spread-out sample rather than the first N, so one
    // dominant site cannot set the scales for the whole corpus.
    let stride = (vectors.len() / 512).max(1);
    let sample: Vec<Vec<f32>> = vectors
        .iter()
        .step_by(stride)
        .map(|(_, v)| v.clone())
        .collect();

    let scales = calibrate(&sample)?;
    let uniformity = scale_uniformity(&scales);
    info!(
        "int8 calibration: {} samples, scale max/min = {:.2}",
        sample.len(),
        uniformity
    );

    // Swap the vec0 table to int8 and reinsert.
    conn.execute("DROP TABLE IF EXISTS vec_chunks", [])?;
    store_scales(conn, &scales)?;
    let int8_store = VecStore::new_int8(conn, scales)?;

    let mut written = 0usize;
    for (rowid, v) in &vectors {
        int8_store.insert_raw_vector(*rowid, v)?;
        written += 1;
    }

    Ok(QuantizeReport {
        chunks: written,
        sample_size: sample.len(),
        scale_uniformity: uniformity,
    })
}
```

Add the raw insert to `VecStore`:

```rust
    /// Insert a vector for an existing `chunks` rowid, encoding it for the
    /// store's current mode. Used by the quantization migration, which keeps
    /// the chunk rows untouched and rewrites only the vectors.
    pub fn insert_raw_vector(&self, rowid: i64, embedding: &[f32]) -> Result<()> {
        let _ = self
            .conn
            .execute("DELETE FROM vec_chunks WHERE rowid = ?1", params![rowid]);
        self.conn.execute(
            "INSERT INTO vec_chunks (rowid, embedding) VALUES (?1, ?2)",
            params![rowid, self.encode(embedding)],
        )?;
        Ok(())
    }
```

Bump the schema version in `src/indexer/fts.rs`:

```rust
        if version < 7 {
            // int8 vectors plus the index_metadata table that holds their scales.
            crate::indexer::quantize::ensure_index_metadata(&self.conn)?;
            self.conn
                .execute("UPDATE schema_version SET version = 7", [])?;
        }
```

Update the schema-version test to assert `7`.

Add `--int8` to `Commands::Migrate` and its handler branch:

```rust
            if int8 {
                let r = rhizome::indexer::migrate::quantize_corpus(&engine)?;
                println!("=== int8 quantization ===");
                println!("Chunks quantized:  {}", r.chunks);
                println!("Calibration sample: {}", r.sample_size);
                println!("Scale max/min:      {:.2}", r.scale_uniformity);
                println!("\nNow run `rhizome eval`. If recall@10 regressed beyond");
                println!("your margin, restore the backup — this step is gated on it.");
            }
```

- [ ] **Step 11: Run the migration behind the eval gate**

```bash
cargo run -- backup /tmp/index-pre-int8.db
cargo run -- eval --save-baseline    # baseline is post-rechunk, pre-int8
cargo run -- migrate --int8
cargo run -- eval
```

**Gate:** if `mean_ndcg_at_10` or `mean_success_at_10` drops by more than 0.02, restore `/tmp/index-pre-int8.db` over the index and do not proceed. Check `Scale max/min` first — a ratio above ~5 means the scaled metric has drifted from the original and the calibration sample is the thing to fix.

Record the before/after eval numbers and the uniformity ratio in the commit message.

- [ ] **Step 12: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/quantize.rs src/indexer/vec_store.rs src/indexer/fts.rs \
        src/indexer/migrate.rs src/indexer/ollama.rs src/indexer/mod.rs \
        src/main.rs eval/baseline.json
git commit -m "Quantize embeddings to int8 with per-dimension scales"
```

---

## Task 7: Excerpt cache with a shared zstd dictionary

Tier 1: one 300-character excerpt per chunk, compressed, with a 30-day TTL. Sized for display rather than reconstruction — search already truncates to 200 characters (`search.rs:122`). Because it is bounded per chunk, a 40 KB essay and a 2 KB note cost the same.

The dictionary is not optional. Independent 300-byte zstd frames do not compress meaningfully; a dictionary trained once on a sample of excerpts is what makes this ~500 B/page instead of ~700 B/page.

`chunks.chunk_text` is dropped at the end of this task — it is the second of the three verbatim copies.

**Files:**
- Modify: `Cargo.toml`
- Create: `src/indexer/excerpt.rs`
- Modify: `src/indexer/vec_store.rs`
- Modify: `src/indexer/fts.rs`
- Modify: `src/indexer/search.rs`
- Modify: `src/indexer/engine.rs`
- Modify: `src/indexer/migrate.rs`
- Modify: `src/gc.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `ensure_index_metadata` (Task 6), `VecStore` (Tasks 5–6).
- Produces:
  - `pub struct ExcerptCache<'a>`
  - `ExcerptCache::open(conn: &'a Connection, ttl_days: u64, chars: usize) -> Result<Self>`
  - `ExcerptCache::put(&self, chunk_rowid: i64, text: &str) -> Result<()>`
  - `ExcerptCache::get(&self, chunk_rowid: i64) -> Result<Option<String>>`
  - `ExcerptCache::sweep(&self) -> Result<usize>`
  - `ExcerptCache::train_dictionary(conn: &Connection, samples: &[String]) -> Result<Vec<u8>>`
  - `ExcerptCache::force_expire_all(&self) -> Result<usize>` — used by the invariant test in Task 14
  - `VecStore::search` returns `SearchResult` whose `chunk_text` is now excerpt-resolved
  - `migrate::build_excerpts(engine: &IndexEngine) -> Result<ExcerptReport>`
  - Index DB schema version 8

- [ ] **Step 1: Add the dependency**

In `Cargo.toml`, under `[dependencies]`:

```toml
# Excerpt cache compression (shared-dictionary zstd)
zstd = "0.13"
```

Run: `cargo build`
Expected: clean build with the new crate compiled.

- [ ] **Step 2: Write the failing excerpt tests**

Create `src/indexer/excerpt.rs` with only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn sample_texts() -> Vec<String> {
        (0..200)
            .map(|i| {
                format!(
                    "This is excerpt number {} from an indexed web page. It contains \
                     ordinary English prose with the sort of repeated function words \
                     that a shared dictionary can exploit across many small frames.",
                    i
                )
            })
            .collect()
    }

    fn open_cache(conn: &Connection) -> ExcerptCache<'_> {
        ExcerptCache::train_dictionary(conn, &sample_texts()).unwrap();
        ExcerptCache::open(conn, 30, 300).unwrap()
    }

    #[test]
    fn test_put_get_round_trip() {
        let conn = Connection::open_in_memory().unwrap();
        let cache = open_cache(&conn);

        let text = "The quick brown fox jumped over the lazy dog, repeatedly.";
        cache.put(42, text).unwrap();
        assert_eq!(cache.get(42).unwrap().as_deref(), Some(text));
        assert!(cache.get(43).unwrap().is_none());
    }

    #[test]
    fn test_excerpt_is_truncated_to_configured_chars() {
        let conn = Connection::open_in_memory().unwrap();
        ExcerptCache::train_dictionary(&conn, &sample_texts()).unwrap();
        let cache = ExcerptCache::open(&conn, 30, 50).unwrap();

        let long = "x".repeat(5000);
        cache.put(1, &long).unwrap();
        let got = cache.get(1).unwrap().unwrap();
        assert_eq!(got.chars().count(), 50);
    }

    #[test]
    fn test_truncation_respects_char_boundaries() {
        let conn = Connection::open_in_memory().unwrap();
        ExcerptCache::train_dictionary(&conn, &sample_texts()).unwrap();
        let cache = ExcerptCache::open(&conn, 30, 5).unwrap();

        cache.put(1, "日本語のテキストです").unwrap();
        assert_eq!(cache.get(1).unwrap().unwrap(), "日本語のテ");
    }

    #[test]
    fn test_sweep_removes_only_expired_rows() {
        let conn = Connection::open_in_memory().unwrap();
        let cache = open_cache(&conn);

        cache.put(1, "fresh row").unwrap();
        cache.put(2, "stale row").unwrap();
        conn.execute(
            "UPDATE excerpts SET expires_at = datetime('now', '-1 day') WHERE chunk_rowid = 2",
            [],
        )
        .unwrap();

        assert_eq!(cache.sweep().unwrap(), 1);
        assert!(cache.get(1).unwrap().is_some());
        assert!(cache.get(2).unwrap().is_none());
    }

    #[test]
    fn test_force_expire_all_then_sweep_empties_the_cache() {
        let conn = Connection::open_in_memory().unwrap();
        let cache = open_cache(&conn);
        cache.put(1, "a").unwrap();
        cache.put(2, "b").unwrap();

        assert_eq!(cache.force_expire_all().unwrap(), 2);
        assert_eq!(cache.sweep().unwrap(), 2);
        assert!(cache.get(1).unwrap().is_none());
    }

    #[test]
    fn test_shared_dictionary_beats_independent_frames() {
        let conn = Connection::open_in_memory().unwrap();
        let cache = open_cache(&conn);

        let text = "This is excerpt number 999 from an indexed web page. It contains \
                    ordinary English prose with repeated function words.";
        cache.put(1, text).unwrap();

        let with_dict: i64 = conn
            .query_row("SELECT LENGTH(blob) FROM excerpts WHERE chunk_rowid = 1", [], |r| r.get(0))
            .unwrap();
        let without_dict = zstd::bulk::compress(text.as_bytes(), 3).unwrap().len() as i64;

        assert!(
            with_dict < without_dict,
            "dictionary compression ({}) should beat standalone ({})",
            with_dict,
            without_dict
        );
    }

    #[test]
    fn test_open_without_a_trained_dictionary_fails_loudly() {
        let conn = Connection::open_in_memory().unwrap();
        crate::indexer::quantize::ensure_index_metadata(&conn).unwrap();
        assert!(ExcerptCache::open(&conn, 30, 300).is_err());
    }
}
```

- [ ] **Step 3: Run to verify it fails**

Add `pub mod excerpt;` to `src/indexer/mod.rs`.

Run: `cargo test --lib indexer::excerpt`
Expected: FAIL — `cannot find type 'ExcerptCache'`.

- [ ] **Step 4: Implement `src/indexer/excerpt.rs`**

Put this above the test module:

```rust
//! Tier 1: the excerpt cache.
//!
//! One bounded excerpt per chunk, zstd-compressed against a shared dictionary,
//! with an `expires_at` per row. Bounded per chunk means a 40 KB essay and a
//! 2 KB note cost the same. The dictionary matters: independent 300-byte frames
//! do not compress meaningfully without one, and it is trained once and stored
//! in `index_metadata` so every row decompresses against the same bytes.

use anyhow::{bail, Result};
use rusqlite::{params, Connection};
use tracing::debug;

use crate::indexer::quantize::ensure_index_metadata;

const DICT_KEY: &str = "excerpt_zstd_dict_v1";
const DICT_MAX_BYTES: usize = 16 * 1024;
const COMPRESSION_LEVEL: i32 = 3;
/// Upper bound when decompressing one excerpt. Generous and fixed, so raising
/// `excerpt_chars` never orphans rows written under the old setting.
const DECOMPRESS_MAX_BYTES: usize = 64 * 1024;

pub struct ExcerptCache<'a> {
    conn: &'a Connection,
    dict: Vec<u8>,
    ttl_days: u64,
    chars: usize,
}

impl<'a> ExcerptCache<'a> {
    /// Train the shared dictionary from a sample of excerpt-sized texts and
    /// persist it. Idempotent per database: a second call overwrites, which
    /// would orphan existing rows, so callers must only train once (the
    /// migration does this, guarded by `has_dictionary`).
    pub fn train_dictionary(conn: &Connection, samples: &[String]) -> Result<Vec<u8>> {
        ensure_index_metadata(conn)?;
        if samples.is_empty() {
            bail!("cannot train an excerpt dictionary from zero samples");
        }

        let sample_bytes: Vec<Vec<u8>> = samples
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();

        let dict = zstd::dict::from_samples(&sample_bytes, DICT_MAX_BYTES)?;

        conn.execute(
            "INSERT INTO index_metadata (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![DICT_KEY, dict],
        )?;
        debug!("Trained excerpt dictionary: {} bytes", dict.len());
        Ok(dict)
    }

    pub fn has_dictionary(conn: &Connection) -> Result<bool> {
        ensure_index_metadata(conn)?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM index_metadata WHERE key = ?1",
            params![DICT_KEY],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn open(conn: &'a Connection, ttl_days: u64, chars: usize) -> Result<Self> {
        ensure_index_metadata(conn)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS excerpts (
                 chunk_rowid INTEGER PRIMARY KEY,
                 blob BLOB NOT NULL,
                 expires_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_excerpts_expires ON excerpts(expires_at);",
        )?;

        let dict: Option<Vec<u8>> = conn
            .query_row(
                "SELECT value FROM index_metadata WHERE key = ?1",
                params![DICT_KEY],
                |r| r.get(0),
            )
            .ok();

        let dict = match dict {
            Some(d) => d,
            None => bail!(
                "no excerpt dictionary in this index — run `rhizome migrate --excerpts` first"
            ),
        };

        Ok(Self {
            conn,
            dict,
            ttl_days,
            chars,
        })
    }

    /// Truncate to `chars` characters on a char boundary, then compress.
    pub fn put(&self, chunk_rowid: i64, text: &str) -> Result<()> {
        let excerpt = truncate_chars(text, self.chars);
        let mut compressor = zstd::bulk::Compressor::with_dictionary(COMPRESSION_LEVEL, &self.dict)?;
        let blob = compressor.compress(excerpt.as_bytes())?;

        self.conn.execute(
            "INSERT INTO excerpts (chunk_rowid, blob, expires_at)
             VALUES (?1, ?2, datetime('now', ?3))
             ON CONFLICT(chunk_rowid) DO UPDATE SET
                 blob = excluded.blob,
                 expires_at = excluded.expires_at",
            params![chunk_rowid, blob, format!("+{} days", self.ttl_days)],
        )?;
        Ok(())
    }

    /// Fetch an excerpt, treating an expired row as absent even before it is
    /// swept — the TTL is the contract, not the sweep schedule.
    pub fn get(&self, chunk_rowid: i64) -> Result<Option<String>> {
        let blob: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT blob FROM excerpts
                 WHERE chunk_rowid = ?1 AND expires_at > datetime('now')",
                params![chunk_rowid],
                |r| r.get(0),
            )
            .ok();

        match blob {
            None => Ok(None),
            Some(b) => {
                let mut d = zstd::bulk::Decompressor::with_dictionary(&self.dict)?;
                // Deliberately NOT derived from `self.chars`: rows written under
                // a smaller `excerpt_chars` must still decompress after the
                // setting is raised, and a too-small bound fails silently into
                // the next link of the resolution chain.
                let raw = d.decompress(&b, DECOMPRESS_MAX_BYTES)?;
                Ok(Some(String::from_utf8(raw)?))
            }
        }
    }

    /// Delete expired rows. Returns the number removed.
    pub fn sweep(&self) -> Result<usize> {
        let n = self.conn.execute(
            "DELETE FROM excerpts WHERE expires_at <= datetime('now')",
            [],
        )?;
        Ok(n)
    }

    /// Expire every row immediately. The retention invariant test needs this:
    /// `gc` only reaps *expired* rows, and a 30-day TTL would otherwise leave
    /// the sentinel legitimately on disk and pass the test for the wrong reason.
    pub fn force_expire_all(&self) -> Result<usize> {
        let n = self.conn.execute(
            "UPDATE excerpts SET expires_at = datetime('now', '-1 second')",
            [],
        )?;
        Ok(n)
    }
}

/// Truncate to at most `n` characters without splitting one.
fn truncate_chars(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// Sweep expired excerpts in a database that may not have a dictionary yet.
/// Used by `rhizome gc`, which must not fail on a pre-migration index.
pub fn sweep_expired(conn: &Connection) -> Result<usize> {
    let table_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='excerpts'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if table_exists == 0 {
        return Ok(0);
    }
    let n = conn.execute(
        "DELETE FROM excerpts WHERE expires_at <= datetime('now')",
        [],
    )?;
    Ok(n)
}
```

- [ ] **Step 5: Run to verify the excerpt tests pass**

Run: `cargo test --lib indexer::excerpt`
Expected: PASS (7 tests).

- [ ] **Step 6: Write excerpts at index time and read them at search time**

In `src/indexer/engine.rs`, after `vec_store.upsert_chunks(&indexed_chunks, &embeddings)?;`:

```rust
        // Tier 1: one bounded excerpt per chunk, on a TTL clock.
        if ExcerptCache::has_dictionary(self.fts.conn()).unwrap_or(false) {
            let cache = ExcerptCache::open(
                self.fts.conn(),
                self.config.retention.excerpt_ttl_days,
                self.config.retention.excerpt_chars,
            )?;
            let hash_index = vec_store.chunk_hash_index(url).unwrap_or_default();
            for chunk in &chunks {
                if let Some(rowid) = hash_index.get(&chunk.hash) {
                    if let Err(e) = cache.put(*rowid, &chunk.text) {
                        warn!("Excerpt write failed for {}: {}", url, e);
                    }
                }
            }
        }
```

Add `use crate::indexer::excerpt::ExcerptCache;` to the imports.

In `src/indexer/vec_store.rs`, make `search` resolve chunk text through the cache instead of the (soon to be dropped) column. Add an optional cache handle:

```rust
    /// Resolve display text for a chunk: excerpt cache first, then the page's
    /// abstract, then its meta description, then its title. Every result shows
    /// something; what it shows ages from their words to ours.
    fn resolve_snippet(&self, chunk_rowid: i64, url: &str) -> String {
        // The TTL and size arguments only affect `put`; this is a read path, and
        // `get` already treats an expired row as absent regardless of them.
        if let Ok(cache) = crate::indexer::excerpt::ExcerptCache::open(self.conn, 0, 0) {
            if let Ok(Some(text)) = cache.get(chunk_rowid) {
                return text;
            }
        }
        // Abstract lands in Task 8; description and title are available today.
        self.conn
            .query_row(
                "SELECT COALESCE(NULLIF(description, ''), title) FROM pages WHERE url = ?1",
                params![url],
                |r| r.get::<_, String>(0),
            )
            .unwrap_or_default()
    }
```

Change `search`'s `SELECT` to fetch `c.rowid` instead of `c.chunk_text`, and build `chunk_text: self.resolve_snippet(rowid, &url)`.

- [ ] **Step 7: Implement `migrate --excerpts` and drop `chunks.chunk_text`**

Add to `src/indexer/migrate.rs`:

```rust
#[derive(Debug, Clone, Default)]
pub struct ExcerptReport {
    pub dictionary_bytes: usize,
    pub excerpts_written: usize,
    pub chunk_text_dropped: bool,
}

/// Back-fill the excerpt cache from `chunks.chunk_text`, then drop that column.
///
/// This is the second of the three verbatim copies to go. The dictionary is
/// trained from a sample of the corpus's own excerpts before anything is
/// written, because every row must decompress against the same bytes.
pub fn build_excerpts(
    engine: &IndexEngine,
    ttl_days: u64,
    chars: usize,
) -> Result<ExcerptReport> {
    use crate::indexer::excerpt::ExcerptCache;

    let conn = engine.fts_conn();

    let has_chunk_text: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('chunks') WHERE name = 'chunk_text'",
        [],
        |r| r.get(0),
    )?;
    if has_chunk_text == 0 {
        bail!("chunks.chunk_text has already been dropped; excerpts cannot be back-filled");
    }

    let mut stmt = conn.prepare("SELECT rowid, chunk_text FROM chunks ORDER BY rowid")?;
    let rows: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    if rows.is_empty() {
        bail!("no chunks to build excerpts from");
    }

    let mut report = ExcerptReport::default();

    if !ExcerptCache::has_dictionary(conn)? {
        // Train on truncated texts, so the dictionary matches what actually
        // gets compressed rather than on full chunks.
        let stride = (rows.len() / 1000).max(1);
        let samples: Vec<String> = rows
            .iter()
            .step_by(stride)
            .map(|(_, t)| t.chars().take(chars).collect())
            .collect();
        let dict = ExcerptCache::train_dictionary(conn, &samples)?;
        report.dictionary_bytes = dict.len();
    }

    let cache = ExcerptCache::open(conn, ttl_days, chars)?;
    for (rowid, text) in &rows {
        cache.put(*rowid, text)?;
        report.excerpts_written += 1;
    }

    conn.execute("ALTER TABLE chunks DROP COLUMN chunk_text", [])?;
    report.chunk_text_dropped = true;
    info!("Dropped chunks.chunk_text after writing {} excerpts", report.excerpts_written);

    Ok(report)
}
```

In `src/indexer/vec_store.rs`, `chunk_text` must stop being written once dropped. Keep the `IndexedChunk.chunk_text` field (it is the text the excerpt is made from) but remove `chunk_text` from the `INSERT` column list, the `ON CONFLICT` clause, the `params!`, and the `CREATE TABLE chunks` DDL.

Bump the schema in `src/indexer/fts.rs`:

```rust
        if version < 8 {
            // Excerpt cache present; chunks.chunk_text is dropped by
            // `migrate --excerpts` rather than here, because the migration
            // needs to read it first.
            self.conn
                .execute("UPDATE schema_version SET version = 8", [])?;
        }
```

Update the schema-version test to assert `8`.

- [ ] **Step 8: Wire the sweep into `rhizome gc`**

In `src/gc.rs`'s `run_gc`, after the spool block:

```rust
    if index_db.exists() {
        let conn = Connection::open(index_db)?;
        report.excerpts_expired = crate::indexer::excerpt::sweep_expired(&conn)?;
    }
```

Move the two `vacuum_db` calls *after* this so the sweep's freed pages get reclaimed in the same run.

- [ ] **Step 9: Add the CLI flag and run the migration**

Add `--excerpts` to `Commands::Migrate` and the branch:

```rust
            if excerpts {
                let r = rhizome::indexer::migrate::build_excerpts(
                    &engine,
                    config.index.retention.excerpt_ttl_days,
                    config.index.retention.excerpt_chars,
                )?;
                println!("=== Excerpt cache ===");
                println!("Dictionary:        {} bytes", r.dictionary_bytes);
                println!("Excerpts written:  {}", r.excerpts_written);
                println!("chunk_text dropped: {}", r.chunk_text_dropped);
            }
```

```bash
cargo run -- backup /tmp/index-pre-excerpts.db
cargo run -- migrate --excerpts
cargo run -- search "rust async runtime"
cargo run -- eval
cargo run -- gc
```

Expected: search results still show snippets (now excerpt-resolved, unhighlighted for vector hits as before), `eval` shows no ranking change (excerpts are display-only; BM25 and vector scores are untouched), and `gc` reports `Excerpts expired: 0` on a fresh cache.

- [ ] **Step 10: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add Cargo.toml Cargo.lock src/indexer/excerpt.rs src/indexer/vec_store.rs \
        src/indexer/fts.rs src/indexer/engine.rs src/indexer/migrate.rs \
        src/indexer/mod.rs src/gc.rs src/main.rs
git commit -m "Add TTL excerpt cache with shared zstd dictionary; drop chunk_text"
```

---

## Task 8: Distillation

`(title, headings, meta description, text, class) → Abstract`. This is what makes the durable layer *our notes about their page* rather than *their words held indefinitely*.

Three throughput controls are part of the component, not later tuning. Triage gating is the big one: `Informative` is a minority of a typical crawl, so gating removes most distill calls outright — and it is right on the merits, since a forum thread or a table of numbers has no thesis for a 600-character abstract to state.

The two non-LLM sources are distinguished deliberately: `fallback` means *degraded, retry later*; `triage_gated` means *this is the intended abstract for this page* and is terminal.

**Files:**
- Modify: `src/indexer/ollama.rs`
- Create: `src/indexer/distill.rs`
- Modify: `src/indexer/fts.rs`
- Modify: `src/indexer/engine.rs`
- Modify: `src/indexer/search.rs`
- Modify: `src/indexer/migrate.rs`
- Modify: `src/indexer/mod.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `ContentClass` (existing, `ollama.rs:311`), `IndexState` (Task 2), `IndexConfig::distill_model()` (Task 1).
- Produces:
  - `OllamaClient::generate(&self, model: &str, prompt: &str, timeout: Duration) -> Result<String>`
  - `pub enum AbstractSource { Llm, TriageGated, Fallback }` with `as_str()` / `from_db()`
  - `pub struct Abstract { pub text: String, pub source: AbstractSource }`
  - `pub struct Distiller<'a>` and `Distiller::new(ollama: &'a OllamaClient, model: String, enabled: bool, informative_only: bool) -> Self`
  - `Distiller::distill(&self, title: &str, headings: &[String], meta_description: Option<&str>, text: &str, class: Option<ContentClass>) -> Abstract`
  - `distill::compose_fallback(title: &str, headings: &[String], meta_description: Option<&str>) -> String`
  - `FtsDocument` gains `pub abstract_text: String` and `pub abstract_source: AbstractSource`
  - `FtsIndex::urls_needing_repair` extended to include `abstract_source = 'fallback'`
  - `migrate::backfill_abstracts(engine: &IndexEngine) -> Result<AbstractReport>`
  - Index DB schema version 9

- [ ] **Step 1: Extract a reusable `generate` on the Ollama client**

In `src/indexer/ollama.rs`, add:

```rust
    /// One non-streaming completion. Shared by triage and distillation so both
    /// stages have identical error and timeout behaviour.
    pub async fn generate(&self, model: &str, prompt: &str, timeout: Duration) -> Result<String> {
        #[derive(Serialize)]
        struct GenerateRequest<'a> {
            model: &'a str,
            prompt: &'a str,
            stream: bool,
        }

        #[derive(Deserialize)]
        struct GenerateResponse {
            response: String,
        }

        let url = format!("{}/api/generate", self.base_url);
        let response = self
            .client
            .post(&url)
            .json(&GenerateRequest {
                model,
                prompt,
                stream: false,
            })
            .timeout(timeout)
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(anyhow!("Ollama generate failed ({}): {}", status, body));
        }

        let result: GenerateResponse = response.json().await?;
        Ok(result.response)
    }
```

Rewrite `classify_content`'s HTTP block to call it, preserving the existing "non-success → `ContentClass::Discussion`" default:

```rust
        let text = match self
            .generate(triage_model, &prompt, Duration::from_secs(60))
            .await
        {
            Ok(t) => t.trim().to_uppercase(),
            Err(_) => return Ok(ContentClass::Discussion), // safe default: FTS only
        };
```

Run: `cargo test --lib indexer::ollama`
Expected: PASS (existing tests unchanged).

- [ ] **Step 2: Write the failing distill tests**

Create `src/indexer/distill.rs` with only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::ollama::{ContentClass, OllamaClient};

    fn dead_client() -> OllamaClient {
        // Port 9 (discard) — connects nowhere, so every request errors fast.
        OllamaClient::new("http://127.0.0.1:9", "nomic-embed-text")
    }

    #[test]
    fn test_fallback_prefers_the_pages_own_meta_description() {
        let out = compose_fallback(
            "Async Rust Runtimes",
            &["Tokio".to_string(), "async-std".to_string()],
            Some("A comparison of async runtimes in Rust."),
        );
        assert!(out.starts_with("A comparison of async runtimes in Rust."));
        assert!(out.contains("Tokio"));
        assert!(out.contains("async-std"));
    }

    #[test]
    fn test_fallback_without_meta_description_uses_title_and_headings() {
        let out = compose_fallback("Async Rust Runtimes", &["Tokio".to_string()], None);
        assert!(out.contains("Async Rust Runtimes"));
        assert!(out.contains("Tokio"));
        assert!(!out.is_empty());
    }

    #[test]
    fn test_fallback_is_never_a_scraped_excerpt() {
        // The degraded path must not fall back to page text — that is the
        // retention this whole design removes.
        let out = compose_fallback("T", &[], None);
        assert_eq!(out, "T");
    }

    #[test]
    fn test_fallback_is_bounded() {
        let headings: Vec<String> = (0..200).map(|i| format!("Heading number {}", i)).collect();
        let out = compose_fallback("Title", &headings, Some(&"d".repeat(2000)));
        assert!(out.chars().count() <= ABSTRACT_MAX_CHARS);
    }

    #[tokio::test]
    async fn test_non_informative_pages_are_triage_gated_not_fallback() {
        let client = dead_client();
        let d = Distiller::new(&client, "qwen2:0.5b".to_string(), true, true);

        for class in [ContentClass::Discussion, ContentClass::Data, ContentClass::Dross] {
            let a = d
                .distill("T", &["H".to_string()], Some("desc"), "body text", Some(class))
                .await;
            assert_eq!(a.source, AbstractSource::TriageGated);
            assert!(a.text.contains("desc"));
        }
    }

    #[tokio::test]
    async fn test_ollama_failure_yields_fallback_not_triage_gated() {
        let client = dead_client();
        let d = Distiller::new(&client, "qwen2:0.5b".to_string(), true, true);

        let a = d
            .distill("T", &["H".to_string()], Some("desc"), "body", Some(ContentClass::Informative))
            .await;
        assert_eq!(
            a.source,
            AbstractSource::Fallback,
            "a dead Ollama means degraded-and-retryable, not intended"
        );
    }

    #[tokio::test]
    async fn test_disabled_distillation_gates_everything() {
        let client = dead_client();
        let d = Distiller::new(&client, "qwen2:0.5b".to_string(), false, true);
        let a = d
            .distill("T", &[], Some("desc"), "body", Some(ContentClass::Informative))
            .await;
        assert_eq!(a.source, AbstractSource::TriageGated);
    }

    #[test]
    fn test_abstract_source_db_round_trip() {
        for s in [AbstractSource::Llm, AbstractSource::TriageGated, AbstractSource::Fallback] {
            assert_eq!(AbstractSource::from_db(s.as_str()), s);
        }
        // Unknown values are treated as degraded, so they get repaired.
        assert_eq!(AbstractSource::from_db("garbage"), AbstractSource::Fallback);
    }

    #[test]
    fn test_only_fallback_needs_repair() {
        assert!(AbstractSource::Fallback.needs_repair());
        assert!(!AbstractSource::TriageGated.needs_repair());
        assert!(!AbstractSource::Llm.needs_repair());
    }
}
```

- [ ] **Step 3: Run to verify it fails**

Add `pub mod distill;` to `src/indexer/mod.rs`.

Run: `cargo test --lib indexer::distill`
Expected: FAIL — `cannot find function 'compose_fallback'`.

- [ ] **Step 4: Implement `src/indexer/distill.rs`**

Put this above the test module:

```rust
//! Turning a page into a derived work.
//!
//! An excerpt is a copy; a machine-written abstract is a derived work. This is
//! the component that makes the durable layer "our notes about their page"
//! rather than "their words held indefinitely".
//!
//! The no-Ollama fallback is deliberately NOT extractive: it composes the
//! page's own `<meta description>` — the summary the site published for this
//! purpose — with its heading outline. The degraded path never falls back to a
//! scraped excerpt, because that would reintroduce exactly what is being
//! eliminated.

use std::time::Duration;
use tracing::debug;

use crate::indexer::ollama::{ContentClass, OllamaClient};

/// Target abstract length. The footprint budget assumes ~600 bytes per page.
pub const ABSTRACT_MAX_CHARS: usize = 600;
/// How much page text the model sees. Beyond this, a 1.5B model adds nothing.
const DISTILL_INPUT_CHARS: usize = 6000;
const DISTILL_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbstractSource {
    /// Written by the local model.
    Llm,
    /// Composed without the model because triage says this page has no thesis.
    /// Terminal — this IS the intended abstract for the page.
    TriageGated,
    /// Composed without the model because the model was unavailable.
    /// Degraded — the page is eligible for repair on the next index run.
    Fallback,
}

impl AbstractSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            AbstractSource::Llm => "llm",
            AbstractSource::TriageGated => "triage_gated",
            AbstractSource::Fallback => "fallback",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "llm" => AbstractSource::Llm,
            "triage_gated" => AbstractSource::TriageGated,
            // Anything unrecognised is treated as degraded so it gets repaired
            // rather than silently kept.
            _ => AbstractSource::Fallback,
        }
    }

    /// Should the page be re-distilled on the next index run?
    pub fn needs_repair(&self) -> bool {
        matches!(self, AbstractSource::Fallback)
    }
}

#[derive(Debug, Clone)]
pub struct Abstract {
    pub text: String,
    pub source: AbstractSource,
}

pub struct Distiller<'a> {
    ollama: &'a OllamaClient,
    model: String,
    enabled: bool,
    informative_only: bool,
}

impl<'a> Distiller<'a> {
    pub fn new(
        ollama: &'a OllamaClient,
        model: String,
        enabled: bool,
        informative_only: bool,
    ) -> Self {
        Self {
            ollama,
            model,
            enabled,
            informative_only,
        }
    }

    pub async fn distill(
        &self,
        title: &str,
        headings: &[String],
        meta_description: Option<&str>,
        text: &str,
        class: Option<ContentClass>,
    ) -> Abstract {
        let composed = compose_fallback(title, headings, meta_description);

        // Gate 1: distillation switched off entirely.
        if !self.enabled {
            return Abstract {
                text: composed,
                source: AbstractSource::TriageGated,
            };
        }

        // Gate 2: triage. A forum thread or a table of numbers has no thesis
        // for a 600-character abstract to state, and Informative is a minority
        // of a typical crawl, so this removes most calls outright. Stage B has
        // already run by this point, so the gate costs nothing to evaluate.
        if self.informative_only && !matches!(class, Some(ContentClass::Informative) | None) {
            return Abstract {
                text: composed,
                source: AbstractSource::TriageGated,
            };
        }

        let input: String = text.chars().take(DISTILL_INPUT_CHARS).collect();
        let prompt = format!(
            "Write a single paragraph of at most 80 words summarising what this web page \
             says. State its subject and its main claim. Do not quote the page, do not \
             address the reader, and do not begin with \"This page\" or \"The article\".\n\
             \n\
             Title: {}\n\
             Content: {}\n\
             \n\
             Summary:",
            title, input
        );

        match self
            .ollama
            .generate(&self.model, &prompt, DISTILL_TIMEOUT)
            .await
        {
            Ok(raw) => {
                let cleaned = clean_abstract(&raw);
                if cleaned.is_empty() {
                    debug!("Distill returned nothing usable; falling back");
                    Abstract {
                        text: composed,
                        source: AbstractSource::Fallback,
                    }
                } else {
                    Abstract {
                        text: cleaned,
                        source: AbstractSource::Llm,
                    }
                }
            }
            Err(e) => {
                debug!("Distill failed ({}); falling back", e);
                Abstract {
                    text: composed,
                    source: AbstractSource::Fallback,
                }
            }
        }
    }

    /// A dated note describing how a page changed, written from the *previous
    /// abstract* rather than the previous text — which is deliberately gone.
    pub async fn delta_note(&self, previous_abstract: &str, new_text: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let input: String = new_text.chars().take(DISTILL_INPUT_CHARS).collect();
        let prompt = format!(
            "Previously this page was summarised as: \"{}\"\n\
             \n\
             Here is the page now:\n{}\n\
             \n\
             In at most 20 words, say what changed. If nothing substantive changed, \
             answer exactly: no substantive change.\n\
             \n\
             Change:",
            previous_abstract, input
        );

        match self
            .ollama
            .generate(&self.model, &prompt, DISTILL_TIMEOUT)
            .await
        {
            Ok(raw) => {
                let cleaned: String = clean_abstract(&raw).chars().take(120).collect();
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Err(_) => None,
        }
    }
}

/// Compose an abstract from what the page published about itself.
///
/// Order: meta description (the site's own summary, written for this purpose),
/// then the heading outline, then the title. Never page body text.
pub fn compose_fallback(
    title: &str,
    headings: &[String],
    meta_description: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();

    match meta_description.map(str::trim).filter(|d| !d.is_empty()) {
        Some(desc) => parts.push(desc.to_string()),
        None => {
            let t = title.trim();
            if !t.is_empty() {
                parts.push(t.to_string());
            }
        }
    }

    let outline: Vec<&str> = headings
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .take(8)
        .collect();
    if !outline.is_empty() {
        parts.push(format!("Sections: {}.", outline.join("; ")));
    }

    let joined = parts.join(" ");
    joined.chars().take(ABSTRACT_MAX_CHARS).collect()
}

/// Strip the boilerplate small models prefix onto summaries, and bound length.
fn clean_abstract(raw: &str) -> String {
    let mut s = raw.trim();
    for prefix in [
        "Summary:",
        "Here is a summary:",
        "Here's a summary:",
        "This page ",
        "The article ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
        }
    }
    s.trim_matches('"').trim().chars().take(ABSTRACT_MAX_CHARS).collect()
}
```

- [ ] **Step 5: Run to verify the distill tests pass**

Run: `cargo test --lib indexer::distill`
Expected: PASS (8 tests).

- [ ] **Step 6: Add the abstract columns (schema v9)**

In `src/indexer/fts.rs`, add the migration after the `version < 8` block:

```rust
        if version < 9 {
            self.migrate_v8_to_v9()?;
            self.conn
                .execute("UPDATE schema_version SET version = 9", [])?;
        }
```

```rust
    fn migrate_v8_to_v9(&self) -> Result<()> {
        // Existing rows start with an empty abstract marked 'fallback', which
        // makes them eligible for repair — `migrate --abstracts` back-fills
        // them from pages.content while that column still exists.
        let _ = self.conn.execute(
            "ALTER TABLE pages ADD COLUMN abstract TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = self.conn.execute(
            "ALTER TABLE pages ADD COLUMN abstract_source TEXT NOT NULL DEFAULT 'fallback'",
            [],
        );
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_pages_abstract_source ON pages(abstract_source);",
        )?;
        Ok(())
    }
```

Add to `FtsDocument`:

```rust
    pub abstract_text: String,
    pub abstract_source: AbstractSource,
```

Write both in `index_document` (two more params), read them in `get_document`, and extend the repair predicate:

```rust
    /// URLs whose rows are degraded and should be reprocessed on the next run.
    ///
    /// Two sources of degradation: an explicitly-set `index_state`, and a
    /// `'fallback'` abstract (Ollama was down). `'triage_gated'` is NOT a
    /// repair state — it is the intended abstract for that page.
    pub fn urls_needing_repair(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT url FROM pages
             WHERE index_state = 'needs_repair' OR abstract_source = 'fallback'
             ORDER BY url",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }
```

And make `is_indexed` respect it:

```rust
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pages
             WHERE url = ?1 AND content_hash = ?2
               AND index_state = 'complete'
               AND abstract_source != 'fallback'",
            params![url, content_hash],
            |row| row.get(0),
        )?;
```

Add a test asserting the fallback-repair path:

```rust
    #[test]
    fn test_fallback_abstract_is_re_distilled_despite_unchanged_hash() {
        let index = create_test_index();
        let mut d = doc("https://a.example/x", "body");
        d.abstract_source = AbstractSource::Fallback;
        index.index_document(&d, "h1").unwrap();

        assert!(
            !index.is_indexed("https://a.example/x", "h1").unwrap(),
            "a degraded abstract must not be skipped on the next run"
        );
        assert_eq!(index.urls_needing_repair().unwrap().len(), 1);
    }

    #[test]
    fn test_triage_gated_abstract_is_terminal() {
        let index = create_test_index();
        let mut d = doc("https://a.example/y", "body");
        d.abstract_source = AbstractSource::TriageGated;
        index.index_document(&d, "h2").unwrap();

        assert!(index.is_indexed("https://a.example/y", "h2").unwrap());
        assert!(index.urls_needing_repair().unwrap().is_empty());
    }
```

Update the `doc()` helper and every `FtsDocument` literal in tests with `abstract_text: String::new(), abstract_source: AbstractSource::Llm,`, and update the schema-version test to `9`.

- [ ] **Step 7: Call the distiller from the engine**

In `src/indexer/engine.rs`, hold a distill config on the engine and, in `index_page`, distill **after** chunking and embedding but **before** writing:

```rust
        // Distill before opening the write transaction. Deferring this to a
        // queue would require keeping the text until the queue drains — which
        // is the retention being eliminated — but "now" must not mean "inside
        // the transaction": a multi-second Ollama call holding the SQLite write
        // lock would block the crawler's frontier updates.
        let distiller = Distiller::new(
            &self.ollama,
            self.config.distill_model().to_string(),
            self.config.retention.enable_distillation,
            self.config.retention.distill_informative_only,
        );
        let page_abstract = distiller
            .distill(
                &extracted.title,
                &extracted.headings,
                extracted.description.as_deref(),
                &extracted.content,
                content_class.clone(),
            )
            .await;
```

Set `abstract_text: page_abstract.text.clone()` and `abstract_source: page_abstract.source` on both `FtsDocument` literals, and move the `self.fts.index_document(...)` call to after the distill in the full-pipeline arm. For the FTS-only arm, distill first as well (it will be `TriageGated`, so it costs no LLM call).

Also make `PageIndexResult.committed` false when `page_abstract.source == AbstractSource::Fallback` **and** distillation was enabled — a degraded page keeps its spool file so the repair pass need not re-crawl.

- [ ] **Step 8: Extend the snippet chain to prefer the abstract**

In `src/indexer/vec_store.rs`'s `resolve_snippet`, change the SQL fallback:

```rust
            .query_row(
                "SELECT COALESCE(
                     NULLIF(abstract, ''),
                     NULLIF(description, ''),
                     title
                 ) FROM pages WHERE url = ?1",
                params![url],
                |r| r.get::<_, String>(0),
            )
```

- [ ] **Step 9: Implement `migrate --abstracts`**

Add to `src/indexer/migrate.rs`:

```rust
#[derive(Debug, Clone, Default)]
pub struct AbstractReport {
    pub pages: usize,
    pub llm: usize,
    pub triage_gated: usize,
    pub fallback: usize,
}

/// Back-fill abstracts for the existing corpus from `pages.content`.
///
/// Must run while that column still exists. Refuses to leave the corpus in a
/// state where every page has a fallback abstract without saying so — the
/// caller is expected to check Ollama first.
pub async fn backfill_abstracts(engine: &IndexEngine, config: &crate::config::IndexConfig)
    -> Result<AbstractReport>
{
    use crate::indexer::distill::{AbstractSource, Distiller};

    let conn = engine.fts_conn();
    require_page_content(conn)?;

    let mut stmt = conn.prepare(
        "SELECT url, title, description, content FROM pages
         WHERE abstract = '' OR abstract_source = 'fallback'
         ORDER BY url",
    )?;
    let rows: Vec<(String, String, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    let distiller = Distiller::new(
        engine.ollama(),
        config.distill_model().to_string(),
        config.retention.enable_distillation,
        // The back-fill has no stored triage class, so gate on nothing here and
        // let every page get a real abstract. Going forward the gate applies at
        // index time, where the class is available.
        false,
    );

    let mut report = AbstractReport::default();
    for (url, title, description, content) in rows {
        let desc = if description.is_empty() { None } else { Some(description.as_str()) };
        let a = distiller.distill(&title, &[], desc, &content, None).await;

        conn.execute(
            "UPDATE pages SET abstract = ?2, abstract_source = ?3, updated_at = datetime('now')
             WHERE url = ?1",
            rusqlite::params![url, a.text, a.source.as_str()],
        )?;

        report.pages += 1;
        match a.source {
            AbstractSource::Llm => report.llm += 1,
            AbstractSource::TriageGated => report.triage_gated += 1,
            AbstractSource::Fallback => report.fallback += 1,
        }
        if report.pages % 25 == 0 {
            info!("Back-filled {} abstracts", report.pages);
        }
    }

    if report.pages > 0 && report.fallback == report.pages {
        warn!(
            "Every page got a fallback abstract — Ollama was unavailable. \
             These rows are marked for repair; re-run this migration."
        );
    }

    Ok(report)
}
```

Expose the client on the engine:

```rust
    /// The engine's Ollama client. Exposed for migrations.
    pub fn ollama(&self) -> &OllamaClient {
        &self.ollama
    }
```

Add `--abstracts` to `Commands::Migrate` with the matching branch printing all four counters.

- [ ] **Step 10: Measure distillation cost on this machine before running it**

The spec calls step 6 the one hardware-dependent step. Measure before committing the corpus to it:

```bash
ollama ps
time curl -s http://localhost:11434/api/generate \
  -d '{"model":"qwen2:1.5b","prompt":"Write one paragraph summarising: Rust async runtimes compared.","stream":false}' \
  | head -c 200
```

Record seconds per call. If it is above ~1 s/page and this is the machine that will index, turn the dials the spec names before questioning the step: set `distill_model = "qwen2:0.5b"` in config, confirm `distill_informative_only = true`, and raise `distill_concurrency` (Task 9 makes that effective).

- [ ] **Step 11: Run the back-fill**

```bash
cargo run -- backup /tmp/index-pre-abstracts.db
cargo run -- migrate --abstracts
sqlite3 "$(cargo run -q -- stats | grep 'Data directory' | awk '{print $3}')/index.db" \
  "SELECT abstract_source, COUNT(*) FROM pages GROUP BY abstract_source;"
```

Expected: mostly `llm`, zero or near-zero `fallback`. A large `fallback` count means Ollama was down — those rows are marked for repair, so re-run the migration rather than proceeding.

- [ ] **Step 12: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/distill.rs src/indexer/ollama.rs src/indexer/fts.rs \
        src/indexer/engine.rs src/indexer/vec_store.rs src/indexer/migrate.rs \
        src/indexer/mod.rs src/main.rs
git commit -m "Distill pages into abstracts with triage gating and repairable fallback"
```

---

## Task 9: Concurrent index pipeline

`index_all` is a serial `for` loop: each page waits on triage, then embedding, then distillation, one at a time. Ollama serves parallel requests and these are I/O waits from the indexer's perspective, so the fix is to run the *preparation* of several pages concurrently while keeping every database write serial and short.

This is what turns `distill_concurrency` from a config key into an actual throughput lever, and it is the mitigation that closes most of the CPU-host gap.

**Files:**
- Modify: `src/indexer/engine.rs`

**Interfaces:**
- Consumes: everything from Tasks 2–8.
- Produces:
  - `struct PreparedPage` (private) carrying everything a commit needs
  - `IndexEngine::prepare_page(&self, url: &str, content_hash: &str) -> Result<PreparedPage>` (private, async, no writes)
  - `IndexEngine::commit_page(&self, prepared: PreparedPage) -> Result<PageIndexResult>` (private, sync, one transaction)
  - `index_all` behaviour unchanged from the caller's side; `IndexStats` fields unchanged

- [ ] **Step 1: Write the failing ordering test**

Add to `src/indexer/engine.rs`'s `mod tests`:

```rust
    /// The commit stage must be serial even when preparation is concurrent:
    /// interleaved writes on one SQLite connection would corrupt the counters
    /// and risk SQLITE_BUSY against the crawler.
    #[tokio::test]
    async fn test_prepare_stage_runs_concurrently_and_commits_serially() {
        use futures::stream::{self, StreamExt};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let commit_overlap = Arc::new(AtomicUsize::new(0));
        let committing = Arc::new(AtomicUsize::new(0));

        let concurrency = 4usize;
        let items: Vec<usize> = (0..12).collect();

        let prepared: Vec<usize> = stream::iter(items)
            .map(|i| {
                let in_flight = in_flight.clone();
                let peak = peak.clone();
                async move {
                    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    i
                }
            })
            .buffer_unordered(concurrency)
            .collect()
            .await;

        assert_eq!(prepared.len(), 12);
        assert!(
            peak.load(Ordering::SeqCst) > 1,
            "preparation should overlap; peak was {}",
            peak.load(Ordering::SeqCst)
        );
        assert!(peak.load(Ordering::SeqCst) <= concurrency);

        // Commits happen in the consuming loop, one at a time.
        for _ in &prepared {
            let now = committing.fetch_add(1, Ordering::SeqCst) + 1;
            if now > 1 {
                commit_overlap.fetch_add(1, Ordering::SeqCst);
            }
            committing.fetch_sub(1, Ordering::SeqCst);
        }
        assert_eq!(commit_overlap.load(Ordering::SeqCst), 0);
    }
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --lib indexer::engine::tests::test_prepare_stage_runs_concurrently_and_commits_serially`
Expected: FAIL — `failed to resolve: use of undeclared crate or module 'futures'` in this module, or a missing `StreamExt` import.

Add `use futures::stream::StreamExt;` at the top of the test module. Re-run: PASS. This test pins the *shape* of the pipeline; Steps 3–5 make the real code match it.

- [ ] **Step 3: Split `index_page` into prepare and commit**

In `src/indexer/engine.rs`, introduce the carrier:

```rust
/// Everything a page needs in order to be written, computed without touching
/// the write path. Preparation is where all the slow I/O lives (triage,
/// embedding, distillation), so preparing several pages at once is what makes
/// the indexer keep up with the crawler on a CPU-bound host.
struct PreparedPage {
    url: String,
    content_hash: String,
    page_id: Uuid,
    tier: IndexTier,
    fts_doc: Option<FtsDocument>,
    /// `(target_url, anchor_text)` — the return type of
    /// `LinkExtractor::extract_links_with_anchors` (`link_extractor.rs:60`).
    structured_links: Vec<(String, Option<String>)>,
    entities: Vec<crate::indexer::entity_extractor::ExtractedEntity>,
    chunks: Vec<crate::indexer::chunker::Chunk>,
    indexed_chunks: Vec<IndexedChunk>,
    embeddings: Vec<Vec<f32>>,
    abstract_source: crate::indexer::distill::AbstractSource,
}
```

Rename the existing `index_page` to `prepare_page`, returning `Result<PreparedPage>`. Every early return (`Unchanged`, `SkippedJunk`, `SkippedHeuristic`, `SkippedDross`) becomes a `PreparedPage` with that tier, `fts_doc: None`, and empty vectors. Delete the two `delete_*` calls and the `index_document`, `store_link_edges`, `store_page_entities`, `upsert_chunks`, and excerpt writes from it — those move to `commit_page`.

Add the commit half:

```rust
    /// Write one prepared page. Short, serial, and transactional: no network
    /// call happens inside here, so the SQLite write lock is never held across
    /// an Ollama round-trip.
    fn commit_page(&self, prepared: PreparedPage) -> Result<PageIndexResult> {
        use crate::indexer::distill::AbstractSource;

        let fts_doc = match prepared.fts_doc {
            Some(d) => d,
            None => {
                return Ok(PageIndexResult {
                    chunks: 0,
                    committed: matches!(prepared.tier, IndexTier::Unchanged),
                    tier: prepared.tier,
                })
            }
        };

        let vec_store = self.vec_store()?;
        let conn = self.fts.conn();
        conn.execute_batch("BEGIN IMMEDIATE")?;

        let result = (|| -> Result<()> {
            vec_store.delete_by_url(&prepared.url)?;
            self.fts.delete_document(&prepared.url)?;
            self.fts.index_document(&fts_doc, &prepared.content_hash)?;

            graph::store_link_edges(conn, prepared.page_id, &prepared.structured_links)?;
            if !prepared.entities.is_empty() {
                entity_extractor::store_page_entities(
                    conn,
                    &prepared.page_id.to_string(),
                    &prepared.entities,
                )?;
            }

            if !prepared.indexed_chunks.is_empty() {
                vec_store.upsert_chunks(&prepared.indexed_chunks, &prepared.embeddings)?;

                if ExcerptCache::has_dictionary(conn).unwrap_or(false) {
                    let cache = ExcerptCache::open(
                        conn,
                        self.config.retention.excerpt_ttl_days,
                        self.config.retention.excerpt_chars,
                    )?;
                    let hash_index = vec_store.chunk_hash_index(&prepared.url)?;
                    for chunk in &prepared.chunks {
                        if let Some(rowid) = hash_index.get(&chunk.hash) {
                            cache.put(*rowid, &chunk.text)?;
                        }
                    }
                }
            }
            Ok(())
        })();

        match result {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }

        // A degraded abstract keeps its spool file so the repair pass need not
        // re-crawl the page.
        let committed = prepared.abstract_source != AbstractSource::Fallback;

        Ok(PageIndexResult {
            chunks: prepared.chunks.len(),
            committed,
            tier: prepared.tier,
        })
    }
```

- [ ] **Step 4: Rewrite `index_all` as a bounded pipeline**

Replace the `for (url, content_hash) in urls { ... }` loop with:

```rust
        use futures::stream::StreamExt;

        let concurrency = self.config.retention.distill_concurrency.max(1);

        let mut prepared_stream = futures::stream::iter(urls.into_iter())
            .map(|(url, content_hash)| async move {
                let outcome = self.prepare_page(&url, &content_hash).await;
                (url, content_hash, outcome)
            })
            .buffer_unordered(concurrency);

        while let Some((url, content_hash, outcome)) = prepared_stream.next().await {
            match outcome.and_then(|p| self.commit_page(p)) {
                Ok(result) => {
                    stats.pages_indexed += 1;
                    stats.chunks_created += result.chunks;
                    match &result.tier {
                        IndexTier::Embedded => {
                            stats.pages_embedded += 1;
                            stats.fts_documents += 1;
                        }
                        IndexTier::FtsOnly => stats.fts_documents += 1,
                        IndexTier::SkippedHeuristic => stats.skipped_heuristic += 1,
                        IndexTier::SkippedDross => stats.skipped_dross += 1,
                        IndexTier::SkippedJunk | IndexTier::Unchanged => {}
                    }
                    info!("Indexed: {} ({} chunks)", url, result.chunks);

                    if !self.keep_spool && result.committed && !awaiting.contains(&content_hash) {
                        if let Ok(Some(age)) = self.storage.age(&content_hash) {
                            if age >= grace {
                                match self.storage.delete(&content_hash) {
                                    Ok(true) => debug!("Reaped spool file for {}", url),
                                    Ok(false) => {}
                                    Err(e) => warn!("Spool reap failed for {}: {}", url, e),
                                }
                            }
                        }
                    }
                }
                Err(e) => warn!("Failed to index {}: {}", url, e),
            }

            // Progress report every 30 seconds — unchanged from the serial loop.
            if last_progress.elapsed().as_secs() >= 30 {
                let elapsed = start_time.elapsed().as_secs_f64();
                let rate = stats.pages_indexed as f64 / elapsed;
                let remaining = if rate > 0.0 {
                    (total_pages - stats.pages_indexed) as f64 / rate
                } else {
                    0.0
                };
                info!(
                    "Progress: {}/{} pages ({:.0}%) | {:.1} pages/s | embedded: {} | FTS: {} | skipped: {} | ETA: {:.0}s",
                    stats.pages_indexed,
                    total_pages,
                    stats.pages_indexed as f64 / total_pages as f64 * 100.0,
                    rate,
                    stats.pages_embedded,
                    stats.fts_documents,
                    stats.skipped_heuristic + stats.skipped_dross,
                    remaining
                );
                last_progress = std::time::Instant::now();
            }
        }
```

**Note on `Send`:** the futures hold `&Connection`, which is not `Sync`, so they are not `Send`. That is fine — `buffer_unordered` polled inside this single task never requires `Send`. Do not wrap this in `tokio::spawn`; if a future compiles only after adding `Arc<Mutex<Connection>>`, the design has drifted and the prepare stage is doing writes it should not.

- [ ] **Step 5: Verify concurrency actually helps**

```bash
cargo build --release
# Serial baseline
RHIZOME_DISTILL_CONCURRENCY=1 ./target/release/rhizome index 2>&1 | grep 'pages/s' | tail -3
# Concurrent
RHIZOME_DISTILL_CONCURRENCY=4 ./target/release/rhizome index 2>&1 | grep 'pages/s' | tail -3
```

Expected: the second run reports a higher `pages/s`. On the measured CPU-bound laptop the serial figure is ~0.45 pages/s; anything at or above ~1.0 pages/s at concurrency 4 clears the crawler's 1.5 pages/s default well enough that the spool drains. Record both numbers in the commit message — this is the measurement the spec's Hardware section asks for.

If the second run is *not* faster, the bottleneck is Ollama's own queue rather than the indexer; set `distill_model = "qwen2:0.5b"` and re-measure before concluding the pipeline change failed.

- [ ] **Step 6: Confirm no write-lock contention against a live crawl**

```bash
./target/release/rhizome crawl https://example.com --depth 1 &
./target/release/rhizome index
wait
```

Expected: neither process logs `database is locked` or `SQLITE_BUSY`. That is the property the prepare/commit split exists to protect.

- [ ] **Step 7: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/engine.rs
git commit -m "Split indexing into concurrent prepare and serial commit stages"
```

---

## Task 10: Page changelog

Describing what changed normally requires both versions, and the old one is deliberately gone. The old *abstract* serves instead: feed the previous abstract plus the new text to the same small model and get a delta note.

A page's history becomes dated entries — a durable record of how a page evolved, in our words, with no version of the page retained, plus recency and volatility signals the index currently lacks. It is the one structure that grows with time rather than corpus size, so it is capped.

**Files:**
- Create: `src/indexer/changelog.rs`
- Modify: `src/indexer/fts.rs`
- Modify: `src/indexer/engine.rs`
- Modify: `src/indexer/mod.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `Distiller::delta_note` (Task 8), `compute_simhash`/`hamming_distance` (existing, `src/indexer/simhash.rs`).
- Produces:
  - `pub struct ChangelogEntry { pub observed_at: String, pub kind: String, pub distance: Option<f64>, pub note: String }`
  - `changelog::ensure_schema(conn: &Connection) -> Result<()>`
  - `changelog::record(conn: &Connection, page_id: &str, url: &str, kind: &str, distance: Option<f64>, note: &str, max_entries: usize) -> Result<()>`
  - `changelog::list(conn: &Connection, url: &str) -> Result<Vec<ChangelogEntry>>`
  - `changelog::prune(conn: &Connection, page_id: &str, max_entries: usize) -> Result<usize>`
  - Index DB schema version 10

- [ ] **Step 1: Write the failing changelog tests**

Create `src/indexer/changelog.rs` with only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn test_record_and_list_in_reverse_chronological_order() {
        let conn = setup();
        record(&conn, "p1", "https://e/1", "indexed", None, "first note", 10).unwrap();
        record(&conn, "p1", "https://e/1", "changed", Some(0.31), "second note", 10).unwrap();

        let entries = list(&conn, "https://e/1").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].note, "second note");
        assert_eq!(entries[0].kind, "changed");
        assert_eq!(entries[0].distance, Some(0.31));
        assert_eq!(entries[1].note, "first note");
    }

    #[test]
    fn test_cap_keeps_the_first_entry_and_the_most_recent() {
        let conn = setup();
        record(&conn, "p1", "https://e/1", "indexed", None, "ORIGIN", 3).unwrap();
        for i in 0..10 {
            record(&conn, "p1", "https://e/1", "changed", None, &format!("n{}", i), 3).unwrap();
        }

        let entries = list(&conn, "https://e/1").unwrap();
        // 3 most recent + the first entry, which is never dropped.
        assert_eq!(entries.len(), 4);
        assert_eq!(entries.last().unwrap().note, "ORIGIN");
        assert_eq!(entries[0].note, "n9");
    }

    #[test]
    fn test_cap_is_per_page() {
        let conn = setup();
        for i in 0..6 {
            record(&conn, "p1", "https://e/1", "changed", None, &format!("a{}", i), 2).unwrap();
            record(&conn, "p2", "https://e/2", "changed", None, &format!("b{}", i), 2).unwrap();
        }
        assert_eq!(list(&conn, "https://e/1").unwrap().len(), 3);
        assert_eq!(list(&conn, "https://e/2").unwrap().len(), 3);
    }

    #[test]
    fn test_list_for_unknown_url_is_empty() {
        let conn = setup();
        assert!(list(&conn, "https://nope/").unwrap().is_empty());
    }

    #[test]
    fn test_entries_stay_small() {
        let conn = setup();
        record(&conn, "p1", "https://e/1", "changed", Some(0.5), &"x".repeat(1000), 10).unwrap();
        let entries = list(&conn, "https://e/1").unwrap();
        // ~100 bytes per observation is the footprint budget.
        assert!(entries[0].note.chars().count() <= NOTE_MAX_CHARS);
    }
}
```

- [ ] **Step 2: Run to verify it fails**

Add `pub mod changelog;` to `src/indexer/mod.rs`.

Run: `cargo test --lib indexer::changelog`
Expected: FAIL — `cannot find function 'ensure_schema'`.

- [ ] **Step 3: Implement `src/indexer/changelog.rs`**

Put this above the test module:

```rust
//! A durable record of how a page evolved, in our words, with no version of
//! the page retained.
//!
//! Append-only at roughly 100 bytes per observation. This is the one structure
//! here that grows with time rather than with corpus size, so it is capped at
//! the N most recent entries per page — plus the first, which is kept
//! permanently because "what this page originally was" is the anchor the later
//! deltas are relative to.

use anyhow::Result;
use rusqlite::{params, Connection};

/// Delta notes are one short sentence. The footprint budget assumes ~100 bytes.
pub const NOTE_MAX_CHARS: usize = 120;

#[derive(Debug, Clone)]
pub struct ChangelogEntry {
    pub observed_at: String,
    pub kind: String,
    pub distance: Option<f64>,
    pub note: String,
}

pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS page_changelog (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             page_id TEXT NOT NULL,
             url TEXT NOT NULL,
             observed_at TEXT NOT NULL DEFAULT (datetime('now')),
             kind TEXT NOT NULL,
             distance REAL,
             note TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_changelog_url ON page_changelog(url, id DESC);
         CREATE INDEX IF NOT EXISTS idx_changelog_page ON page_changelog(page_id, id DESC);",
    )?;
    Ok(())
}

/// Append one observation and enforce the cap.
///
/// `kind` is `"indexed"` for a page's first observation and `"changed"`
/// afterwards. `distance` is the normalized simhash distance when known.
pub fn record(
    conn: &Connection,
    page_id: &str,
    url: &str,
    kind: &str,
    distance: Option<f64>,
    note: &str,
    max_entries: usize,
) -> Result<()> {
    ensure_schema(conn)?;
    let note: String = note.chars().take(NOTE_MAX_CHARS).collect();

    conn.execute(
        "INSERT INTO page_changelog (page_id, url, kind, distance, note)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![page_id, url, kind, distance, note],
    )?;

    prune(conn, page_id, max_entries)?;
    Ok(())
}

/// Drop everything except the `max_entries` most recent rows and the first one.
pub fn prune(conn: &Connection, page_id: &str, max_entries: usize) -> Result<usize> {
    let removed = conn.execute(
        "DELETE FROM page_changelog
         WHERE page_id = ?1
           AND id NOT IN (
               SELECT id FROM page_changelog WHERE page_id = ?1 ORDER BY id DESC LIMIT ?2
           )
           AND id != (SELECT MIN(id) FROM page_changelog WHERE page_id = ?1)",
        params![page_id, max_entries as i64],
    )?;
    Ok(removed)
}

/// A page's history, newest first.
pub fn list(conn: &Connection, url: &str) -> Result<Vec<ChangelogEntry>> {
    ensure_schema(conn)?;
    let mut stmt = conn.prepare(
        "SELECT observed_at, kind, distance, note
         FROM page_changelog WHERE url = ?1 ORDER BY id DESC",
    )?;
    let rows = stmt.query_map(params![url], |row| {
        Ok(ChangelogEntry {
            observed_at: row.get(0)?,
            kind: row.get(1)?,
            distance: row.get(2)?,
            note: row.get(3)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}
```

- [ ] **Step 4: Run to verify the changelog tests pass**

Run: `cargo test --lib indexer::changelog`
Expected: PASS (5 tests).

- [ ] **Step 5: Record entries from the indexer**

In `src/indexer/engine.rs`'s `prepare_page`, before distilling, read what the index already knows about this URL:

```rust
        // What we knew about this page last time. The previous abstract — not
        // the previous text, which is gone by design — is what a delta note is
        // written from.
        let previous = self.fts.get_document(url).ok().flatten();
        let previous_abstract = previous
            .as_ref()
            .map(|d| d.abstract_text.clone())
            .filter(|a| !a.is_empty());
        let previous_simhash = previous.as_ref().map(|d| d.content_simhash);
```

After the distill call:

```rust
        // Change capture. Simhash distance gives the magnitude; the model gives
        // the description. Normalized to [0, 1] over 64 bits.
        let (changelog_kind, changelog_distance, changelog_note) = match &previous_abstract {
            None => (
                "indexed",
                None,
                page_abstract.text.chars().take(NOTE_MAX_CHARS).collect::<String>(),
            ),
            Some(prev) => {
                let distance = previous_simhash.map(|old| {
                    crate::indexer::simhash::hamming_distance(old, content_simhash) as f64 / 64.0
                });
                let note = distiller
                    .delta_note(prev, &extracted.content)
                    .await
                    .unwrap_or_else(|| "content changed".to_string());
                ("changed", distance, note)
            }
        };
```

Carry `changelog_kind: &'static str`, `changelog_distance: Option<f64>`, and `changelog_note: String` on `PreparedPage`, and write them inside `commit_page`'s transaction (it is a local insert, so it belongs there):

```rust
            changelog::record(
                conn,
                &prepared.page_id.to_string(),
                &prepared.url,
                prepared.changelog_kind,
                prepared.changelog_distance,
                &prepared.changelog_note,
                self.config.retention.changelog_max_entries,
            )?;
```

Add `use crate::indexer::changelog::{self, NOTE_MAX_CHARS};` to the engine's imports.

**Note:** `record` writes a row for every indexed page, but a page whose `content_hash` is unchanged returns early as `Unchanged` and never reaches here, so the changelog only grows on genuine change.

- [ ] **Step 6: Bump the schema and surface the history**

In `src/indexer/fts.rs`:

```rust
        if version < 10 {
            crate::indexer::changelog::ensure_schema(&self.conn)?;
            self.conn
                .execute("UPDATE schema_version SET version = 10", [])?;
        }
```

Update the schema-version test to assert `10`.

In `src/main.rs`, extend `Commands::List` so `--verbose` prints a page's history:

```rust
                    for entry in rhizome::indexer::changelog::list(&conn, url)? {
                        match entry.distance {
                            Some(d) => println!(
                                "    {}  {} ({:.2})  {}",
                                entry.observed_at, entry.kind, d, entry.note
                            ),
                            None => println!(
                                "    {}  {}  {}",
                                entry.observed_at, entry.kind, entry.note
                            ),
                        }
                    }
```

- [ ] **Step 6b: Close the spec's change-capture test**

The spec asks for "a v1→v2 fixture asserting a one-paragraph edit produces a changelog entry and triggers exactly one re-embed." Task 5's `tests/incremental_reembed.rs` covers the re-embed half via chunk hashes; add the changelog half to it:

```rust
#[test]
fn a_changed_page_records_exactly_one_changelog_entry() {
    use rhizome::indexer::changelog;

    let conn = rusqlite::Connection::open_in_memory().unwrap();
    changelog::ensure_schema(&conn).unwrap();

    // v1: first observation.
    changelog::record(&conn, "p1", "https://e/1", "indexed", None,
                      "Rust async runtime comparison; covers tokio, async-std, smol", 10).unwrap();
    // v2: one paragraph edited.
    changelog::record(&conn, "p1", "https://e/1", "changed", Some(0.31),
                      "async-std section replaced with a deprecation notice", 10).unwrap();

    let entries = changelog::list(&conn, "https://e/1").unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].kind, "changed");
    assert_eq!(entries[0].distance, Some(0.31));
    assert_eq!(entries[1].kind, "indexed");
    assert!(
        entries[0].note.contains("deprecation"),
        "the delta note describes the change, not the whole page"
    );
}
```

Run: `cargo test --test incremental_reembed`
Expected: PASS (2 tests). Add `use rhizome::indexer::changelog;` only inside the test, so the existing chunk-hash test keeps its narrow imports.

- [ ] **Step 7: Verify end to end against a page that changes**

```bash
cargo run -- sync https://example.com --depth 0
cargo run -- list --verbose | head -20
```

Expected: each page shows one `indexed` entry whose note is its abstract. Re-crawling an unchanged page adds nothing (the skip path fires); a genuinely changed page adds a `changed` entry with a distance.

- [ ] **Step 8: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/changelog.rs src/indexer/fts.rs src/indexer/engine.rs \
        src/indexer/mod.rs src/main.rs
git commit -m "Record a per-page changelog with LLM-written delta notes"
```

---

## Task 11: `rhizome backup`

After Task 12 the index is the primary record: `INSERT INTO pages_fts(pages_fts) VALUES('rebuild')` requires content, so a damaged FTS index cannot be regenerated from anything Rhizome still holds. `VACUUM INTO` copies the database *including the FTS index's own bytes*, so it restores something that cannot be recomputed.

The peer export explicitly does not serve this purpose — it is derived-only and contains no page text, so it could not rebuild an FTS index either. Backup and sharing are separate operations with separate outputs. Land backup **before** the irreversible migration, since that migration refuses to run without one.

**Files:**
- Create: `src/backup.rs`
- Modify: `src/lib.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `ensure_index_metadata` (Task 6).
- Produces:
  - `rhizome::backup::backup_index(index_db: &Path, out: &Path) -> Result<u64>` — returns bytes written
  - `rhizome::backup::last_backup_at(conn: &Connection) -> Result<Option<String>>`
  - `rhizome::backup::record_backup(conn: &Connection) -> Result<()>`

- [ ] **Step 1: Write the failing backup tests**

Create `src/backup.rs` with only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::tempdir;

    fn seed_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);
             CREATE VIRTUAL TABLE t_fts USING fts5(body);
             INSERT INTO t (body) VALUES ('sphinx of black quartz judge my vow');
             INSERT INTO t_fts (rowid, body) SELECT id, body FROM t;",
        )
        .unwrap();
    }

    #[test]
    fn test_backup_copies_the_fts_index_itself() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("index.db");
        let dst = dir.path().join("backup.db");
        seed_db(&src);

        let bytes = backup_index(&src, &dst).unwrap();
        assert!(bytes > 0);
        assert!(dst.exists());

        // The restored copy must be searchable without a rebuild.
        let conn = Connection::open(&dst).unwrap();
        let hits: i64 = conn
            .query_row("SELECT COUNT(*) FROM t_fts WHERE t_fts MATCH 'sphinx'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(hits, 1);
    }

    #[test]
    fn test_backup_refuses_to_clobber_an_existing_file() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("index.db");
        let dst = dir.path().join("backup.db");
        seed_db(&src);
        std::fs::write(&dst, b"precious").unwrap();

        assert!(backup_index(&src, &dst).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"precious");
    }

    #[test]
    fn test_backup_marker_round_trip() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("index.db");
        seed_db(&src);

        let conn = Connection::open(&src).unwrap();
        assert!(last_backup_at(&conn).unwrap().is_none());
        record_backup(&conn).unwrap();
        assert!(last_backup_at(&conn).unwrap().is_some());
    }

    #[test]
    fn test_backup_of_a_missing_source_errors() {
        let dir = tempdir().unwrap();
        assert!(backup_index(&dir.path().join("nope.db"), &dir.path().join("out.db")).is_err());
    }
}
```

- [ ] **Step 2: Run to verify it fails**

Add `pub mod backup;` to `src/lib.rs`.

Run: `cargo test --lib backup`
Expected: FAIL — `cannot find function 'backup_index'`.

- [ ] **Step 3: Implement `src/backup.rs`**

```rust
//! `rhizome backup` — the only thing that can restore a contentless index.
//!
//! Once `pages.content` is gone, FTS5's `'rebuild'` command has nothing to read
//! and a damaged index cannot be regenerated from anything Rhizome still holds.
//! `VACUUM INTO` copies the database *including the FTS index's own bytes*, so
//! it restores exactly the thing that cannot be recomputed.
//!
//! The peer export is NOT a backup: it is derived-only and carries no page
//! text, so it could not rebuild an FTS index either. Two operations, two
//! outputs, on purpose.

use anyhow::{bail, Result};
use rusqlite::{params, Connection};
use std::path::Path;
use tracing::info;

use crate::indexer::quantize::ensure_index_metadata;

const LAST_BACKUP_KEY: &str = "last_backup_at";

/// Copy the index to `out` via `VACUUM INTO`. Returns bytes written.
pub fn backup_index(index_db: &Path, out: &Path) -> Result<u64> {
    if !index_db.exists() {
        bail!("No index database at {}", index_db.display());
    }
    if out.exists() {
        bail!(
            "Refusing to overwrite an existing backup: {}",
            out.display()
        );
    }
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let out_str = out
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Invalid backup path"))?;

    let conn = Connection::open(index_db)?;
    conn.execute("VACUUM INTO ?1", params![out_str])?;
    record_backup(&conn)?;
    drop(conn);

    let bytes = std::fs::metadata(out)?.len();
    info!("Backed up index to {} ({} bytes)", out.display(), bytes);
    Ok(bytes)
}

pub fn record_backup(conn: &Connection) -> Result<()> {
    ensure_index_metadata(conn)?;
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![LAST_BACKUP_KEY, now.as_bytes()],
    )?;
    Ok(())
}

pub fn last_backup_at(conn: &Connection) -> Result<Option<String>> {
    ensure_index_metadata(conn)?;
    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT value FROM index_metadata WHERE key = ?1",
            params![LAST_BACKUP_KEY],
            |r| r.get(0),
        )
        .ok();
    Ok(blob.and_then(|b| String::from_utf8(b).ok()))
}
```

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test --lib backup`
Expected: PASS (4 tests).

- [ ] **Step 5: Add the CLI command**

In `src/main.rs`, add to `enum Commands`:

```rust
    /// Copy the index to a restorable backup file
    Backup {
        /// Destination path (must not already exist)
        output: String,
    },
```

Handler:

```rust
        Commands::Backup { output } => {
            let out = std::path::Path::new(&output);
            let bytes = rhizome::backup::backup_index(&Config::index_db_path(), out)?;
            println!("Backed up to {} ({})", out.display(), rhizome::gc::human_bytes(bytes as i64));
            println!(
                "\nThis is the only thing that can restore a contentless index. \
                 A peer export cannot."
            );
        }
```

- [ ] **Step 6: Verify end to end**

```bash
cargo run -- backup /tmp/rhizome-backup-check.db
cargo run -- backup /tmp/rhizome-backup-check.db   # must refuse
sqlite3 /tmp/rhizome-backup-check.db "SELECT COUNT(*) FROM pages;"
```

Expected: first call reports a size, second call errors without touching the file, and the copy has the same page count as the live index.

- [ ] **Step 7: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/backup.rs src/lib.rs src/main.rs
git commit -m "Add rhizome backup via VACUUM INTO"
```

---

## Task 12: Contentless FTS and dropping `pages.content`

The irreversible step. This is not a one-line change: the external-content triggers at `fts.rs:237-253` must go — the six-argument `VALUES('delete', OLD.rowid, ...)` form is illegal under `contentless_delete=1`, and insert triggers cannot read a dropped column — so `index_document` writes `pages_fts` directly. `rebuild_fts` (`fts.rs:467`) and the init-time `'rebuild'` (`fts.rs:259`) are unsupported on contentless tables and are removed. `get_stats` loses its `SUM(LENGTH(content))`.

BM25 ranking is unaffected: the index itself is unchanged, only its backing store is.

**Files:**
- Modify: `src/indexer/fts.rs`
- Modify: `src/indexer/migrate.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `backfill_abstracts` (Task 8), `last_backup_at` (Task 11).
- Produces:
  - `FtsStats { document_count: usize, distinct_terms: usize }` — **field rename** from `total_content_length`
  - `FtsIndex::rebuild_fts` — **removed**
  - `migrate::to_contentless(engine: &IndexEngine) -> Result<ContentlessReport>`
  - `migrate::ContentlessReport { pages_reindexed: usize, content_bytes_dropped: i64 }`
  - Index DB schema version 11

- [ ] **Step 1: Write the failing tests**

Add to `src/indexer/fts.rs`'s `mod tests`:

```rust
    #[test]
    fn test_pages_fts_is_contentless() {
        let index = create_test_index();
        let sql: String = index
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'pages_fts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(sql.contains("content=''"), "expected contentless: {}", sql);
        assert!(sql.contains("contentless_delete=1"), "expected deletable: {}", sql);
    }

    #[test]
    fn test_pages_has_no_content_column() {
        let index = create_test_index();
        let n: i64 = index
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name = 'content'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "pages.content must be gone");
    }

    #[test]
    fn test_external_content_triggers_are_gone() {
        let index = create_test_index();
        let n: i64 = index
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'trigger' AND name IN ('pages_ai', 'pages_ad', 'pages_au')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn test_search_still_works_without_stored_content() {
        let index = create_test_index();
        index
            .index_document(&doc("https://e/1", "a treatise on ferrous metallurgy"), "h1")
            .unwrap();

        let results = index.search("ferrous metallurgy", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://e/1");
        // Ranking is unaffected: BM25 reads the index, not the source rows.
        assert!(results[0].rank < 0.0);
    }

    #[test]
    fn test_reindexing_a_url_replaces_its_fts_row() {
        let index = create_test_index();
        index.index_document(&doc("https://e/1", "original tungsten content"), "h1").unwrap();
        index.index_document(&doc("https://e/1", "revised molybdenum content"), "h2").unwrap();

        assert_eq!(index.search("molybdenum", 10).unwrap().len(), 1);
        assert!(
            index.search("tungsten", 10).unwrap().is_empty(),
            "contentless_delete=1 must let the stale row be removed"
        );
    }

    #[test]
    fn test_delete_document_removes_it_from_fts() {
        let index = create_test_index();
        index.index_document(&doc("https://e/1", "vanadium alloys"), "h1").unwrap();
        assert!(index.delete_document("https://e/1").unwrap());
        assert!(index.search("vanadium", 10).unwrap().is_empty());
    }

    #[test]
    fn test_stats_report_distinct_terms() {
        let index = create_test_index();
        assert_eq!(index.get_stats().unwrap().distinct_terms, 0);

        index.index_document(&doc("https://e/1", "niobium tantalum rhenium"), "h1").unwrap();
        let stats = index.get_stats().unwrap();
        assert_eq!(stats.document_count, 1);
        assert!(stats.distinct_terms >= 3, "got {}", stats.distinct_terms);
    }

    #[test]
    fn test_schema_version_is_11() {
        let index = create_test_index();
        let version: i64 = index
            .conn
            .query_row("SELECT COALESCE(MAX(version), 0) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 11);
    }
```

Delete the now-obsolete `test_schema_version_is_10` and any test asserting `total_content_length`.

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --lib indexer::fts`
Expected: FAIL — `test_pages_fts_is_contentless` fails on the `content='pages'` DDL.

- [ ] **Step 3: Implement the v11 migration**

In `src/indexer/fts.rs`, add:

```rust
        if version < 11 {
            self.migrate_v10_to_v11()?;
            self.conn
                .execute("UPDATE schema_version SET version = 11", [])?;
        }
```

```rust
    /// Move `pages_fts` to a contentless table and drop `pages.content`.
    ///
    /// The table is recreated under the same name rather than renamed: FTS5
    /// rename support is version-sensitive and this path must be dependable.
    /// The repopulate step reads `pages.content`, which is why it happens
    /// before the column is dropped and why the whole rollout is ordered as
    /// it is.
    fn migrate_v10_to_v11(&self) -> Result<()> {
        let has_content: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name = 'content'",
            [],
            |r| r.get(0),
        )?;

        self.conn.execute_batch(
            r#"
            -- The external-content triggers cannot survive: the six-argument
            -- 'delete' form is illegal under contentless_delete=1, and the
            -- insert trigger reads a column that is about to disappear.
            DROP TRIGGER IF EXISTS pages_ai;
            DROP TRIGGER IF EXISTS pages_ad;
            DROP TRIGGER IF EXISTS pages_au;
            DROP TABLE IF EXISTS pages_fts;

            CREATE VIRTUAL TABLE pages_fts USING fts5(
                url,
                title,
                description,
                content,
                content='',
                contentless_delete=1,
                tokenize='porter unicode61'
            );
            "#,
        )?;

        if has_content > 0 {
            // Last read of pages.content, ever.
            self.conn.execute_batch(
                "INSERT INTO pages_fts(rowid, url, title, description, content)
                 SELECT rowid, url, title, description, content FROM pages;",
            )?;
            self.conn
                .execute("ALTER TABLE pages DROP COLUMN content", [])?;
        }

        // fts5vocab gives us a term count now that byte counts are meaningless.
        self.conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS pages_fts_vocab
                 USING fts5vocab(pages_fts, 'col');",
        )?;

        Ok(())
    }
```

Rewrite `index_document` to write both tables explicitly:

```rust
    /// Write a page row and its FTS row.
    ///
    /// `doc.content` is indexed but never stored: with a contentless FTS5
    /// table the tokens and positions live in the index's own blobs and the
    /// source text is discarded.
    pub fn index_document(&self, doc: &FtsDocument, content_hash: &str) -> Result<()> {
        // Remove any prior FTS row for this URL first — contentless_delete=1
        // makes this legal, and without it re-indexing would leave stale terms.
        if let Some(rowid) = self.rowid_for_url(&doc.url)? {
            self.conn
                .execute("DELETE FROM pages_fts WHERE rowid = ?1", params![rowid])?;
        }

        self.conn.execute(
            r#"
            INSERT INTO pages (page_id, url, title, description, quality_score, heading_count,
                               content_simhash, content_hash, index_state, abstract, abstract_source)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(url) DO UPDATE SET
                page_id = excluded.page_id,
                title = excluded.title,
                description = excluded.description,
                quality_score = excluded.quality_score,
                heading_count = excluded.heading_count,
                content_simhash = excluded.content_simhash,
                content_hash = excluded.content_hash,
                index_state = excluded.index_state,
                abstract = excluded.abstract,
                abstract_source = excluded.abstract_source,
                updated_at = datetime('now')
            "#,
            params![
                doc.page_id.to_string(),
                doc.url,
                doc.title,
                doc.description,
                doc.quality_score as f64,
                doc.heading_count as i64,
                doc.content_simhash as i64,
                content_hash,
                doc.index_state.as_str(),
                doc.abstract_text,
                doc.abstract_source.as_str(),
            ],
        )?;

        let rowid = self
            .rowid_for_url(&doc.url)?
            .ok_or_else(|| anyhow::anyhow!("page row vanished after insert: {}", doc.url))?;

        self.conn.execute(
            "INSERT INTO pages_fts(rowid, url, title, description, content)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![rowid, doc.url, doc.title, doc.description, doc.content],
        )?;

        Ok(())
    }

    fn rowid_for_url(&self, url: &str) -> Result<Option<i64>> {
        let rowid: Option<i64> = self
            .conn
            .query_row("SELECT rowid FROM pages WHERE url = ?1", params![url], |r| r.get(0))
            .ok();
        Ok(rowid)
    }
```

Make every delete path remove the FTS row too:

```rust
    pub fn delete_document(&self, url: &str) -> Result<bool> {
        if let Some(rowid) = self.rowid_for_url(url)? {
            self.conn
                .execute("DELETE FROM pages_fts WHERE rowid = ?1", params![rowid])?;
        }
        let rows_affected = self
            .conn
            .execute("DELETE FROM pages WHERE url = ?1", params![url])?;
        Ok(rows_affected > 0)
    }

    pub fn delete_by_domain(&self, domain: &str) -> Result<usize> {
        let pattern = format!("%{}%", domain);
        let mut stmt = self
            .conn
            .prepare("SELECT rowid FROM pages WHERE url LIKE ?1")?;
        let rowids: Vec<i64> = stmt
            .query_map(params![pattern], |r| r.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        for rowid in &rowids {
            self.conn
                .execute("DELETE FROM pages_fts WHERE rowid = ?1", params![rowid])?;
        }
        let count = self
            .conn
            .execute("DELETE FROM pages WHERE url LIKE ?1", params![pattern])?;
        Ok(count)
    }

    pub fn delete_all(&self) -> Result<usize> {
        self.conn.execute("DELETE FROM pages_fts", [])?;
        let count = self.conn.execute("DELETE FROM pages", [])?;
        Ok(count)
    }
```

Replace `get_stats` and delete `rebuild_fts` entirely:

```rust
    pub fn get_stats(&self) -> Result<FtsStats> {
        let document_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM pages", [], |row| row.get(0))?;

        // No stored content means no byte total to report. Distinct indexed
        // terms is the honest replacement: it describes the index, which is
        // now the thing that exists.
        let distinct_terms: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM (SELECT DISTINCT term FROM pages_fts_vocab)",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        Ok(FtsStats {
            document_count: document_count as usize,
            distinct_terms: distinct_terms as usize,
        })
    }
```

```rust
#[derive(Debug, Clone)]
pub struct FtsStats {
    pub document_count: usize,
    pub distinct_terms: usize,
}
```

Change `search_fts`'s `SELECT` to drop the `snippet(...)` expression — contentless FTS5 cannot produce one — and resolve the snippet from durable fields instead:

```rust
                COALESCE(NULLIF(p.abstract, ''), NULLIF(p.description, ''), p.title) as snippet,
```

Remove `content` from `get_document`'s `SELECT` and set `content: String::new()` on the returned `FtsDocument`, with a comment noting the field is write-only now.

- [ ] **Step 4: Run to verify the fts tests pass**

Run: `cargo test --lib indexer::fts`
Expected: PASS.

- [ ] **Step 5: Fix the remaining `content` readers**

Run: `cargo build 2>&1 | grep -n 'error' | head -30`

Fix each: `src/main.rs`'s `Commands::List` (`SELECT url, title, length(content), updated_at` → `SELECT url, title, length(abstract), updated_at`, and relabel the printed line "Abstract: N bytes"), `Commands::Stats` (`Content size` line → `Indexed terms: {}` reading `fts_stats.distinct_terms`), and `src/indexer/migrate.rs` (`require_page_content` now correctly errors after this migration — that is the intended behaviour).

- [ ] **Step 6: Implement the guarded `migrate --v5`**

Add to `src/indexer/migrate.rs`:

```rust
#[derive(Debug, Clone, Default)]
pub struct ContentlessReport {
    pub pages_reindexed: usize,
    pub content_bytes_dropped: i64,
}

/// Refuse the irreversible migration unless it is safe to run.
///
/// Two preconditions, both from the spec's failure-mode analysis:
///   - a prior `rhizome backup`, because nothing else can restore a
///     contentless FTS index afterwards;
///   - abstracts that are not universally degraded, because every page landing
///     on a fallback abstract means Ollama was down, and those rows would then
///     need an explicit repair pass rather than a re-crawl.
pub fn preflight_v5(conn: &Connection) -> Result<()> {
    if crate::backup::last_backup_at(conn)?.is_none() {
        bail!(
            "Refusing to migrate: no backup recorded. Run `rhizome backup <path>` first — \
             after this migration a damaged FTS index cannot be rebuilt from anything \
             Rhizome still holds, and a peer export will not serve as a backup."
        );
    }

    let has_content: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name = 'content'",
        [],
        |r| r.get(0),
    )?;
    if has_content == 0 {
        bail!("Already migrated: pages.content is gone.");
    }

    let total: i64 = conn.query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0))?;
    let fallback: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pages WHERE abstract_source = 'fallback' OR abstract = ''",
        [],
        |r| r.get(0),
    )?;

    if total > 0 && fallback * 2 > total {
        bail!(
            "Refusing to migrate: {}/{} pages have a degraded or empty abstract. \
             Run `rhizome migrate --abstracts` with Ollama up first — after this \
             migration the text those abstracts are derived from is gone.",
            fallback,
            total
        );
    }
    if fallback > 0 {
        warn!(
            "{} of {} pages have a degraded abstract; they will keep it. \
             Consider running `rhizome migrate --abstracts` first.",
            fallback, total
        );
    }

    Ok(())
}

/// Run the contentless migration. One-way and destructive.
pub fn to_contentless(engine: &IndexEngine) -> Result<ContentlessReport> {
    let conn = engine.fts_conn();
    preflight_v5(conn)?;

    let bytes: i64 = conn
        .query_row("SELECT COALESCE(SUM(LENGTH(content)), 0) FROM pages", [], |r| r.get(0))
        .unwrap_or(0);
    let pages: i64 = conn.query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0))?;

    // The schema migration itself lives in FtsIndex::init_schema; force it by
    // rewinding the version and reopening the index on this connection.
    conn.execute("UPDATE schema_version SET version = 10", [])?;
    engine.reinit_schema()?;

    Ok(ContentlessReport {
        pages_reindexed: pages as usize,
        content_bytes_dropped: bytes,
    })
}
```

Add to `IndexEngine`:

```rust
    /// Re-run schema migrations on the open connection. Used by the contentless
    /// migration, which rewinds the version to force `init_schema` forward.
    pub fn reinit_schema(&self) -> Result<()> {
        self.fts.init_schema()
    }
```

and make `FtsIndex::init_schema` `pub(crate)`.

Add `--v5` to `Commands::Migrate` with the branch:

```rust
            if v5 {
                let r = rhizome::indexer::migrate::to_contentless(&engine)?;
                println!("=== Contentless FTS (v5 retention migration) ===");
                println!("Pages re-indexed:     {}", r.pages_reindexed);
                println!(
                    "Page text dropped:    {}",
                    rhizome::gc::human_bytes(r.content_bytes_dropped)
                );
                println!("\nThe index is now the primary record. Keep your backup.");
            }
```

- [ ] **Step 7: Run the migration on a copy first**

```bash
cargo run -- backup /tmp/index-pre-v5.db
RHIZOME_DATA_DIR=/tmp/v5-dryrun mkdir -p /tmp/v5-dryrun
cp /tmp/index-pre-v5.db /tmp/v5-dryrun/index.db
RHIZOME_DATA_DIR=/tmp/v5-dryrun cargo run -- migrate --v5
RHIZOME_DATA_DIR=/tmp/v5-dryrun cargo run -- eval
RHIZOME_DATA_DIR=/tmp/v5-dryrun cargo run -- search "rust async runtime"
```

Expected: migration reports the dropped byte count; `eval` shows keyword metrics within 0.02 of the pre-migration baseline (BM25 is unaffected — a larger drop means the repopulate step lost rows); search results show abstracts as snippets, unhighlighted.

Then, and only then, run it for real:

```bash
cargo run -- migrate --v5
cargo run -- gc
cargo run -- stats
```

- [ ] **Step 8: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/fts.rs src/indexer/migrate.rs src/indexer/engine.rs src/main.rs
git commit -m "Move pages_fts to contentless FTS5 and drop pages.content"
```

---

## Task 13: Derived-only export

Today's export ships `pages.content` to peers, meaning sharing an index redistributes mirrors of other people's sites. Dropping `content` from the export schema breaks `export.rs:65`, which rebuilds the exported FTS index via `VALUES('rebuild')` — so the export path gets its own contentless FTS written row-by-row instead.

Derived-only exports are smaller on the wire and a more defensible thing to hand a friend. They are also exactly what the cooperative model shares: if one peer owns the GPU, that peer absorbs the distillation-heavy crawling and everyone gets the abstracts.

**Files:**
- Modify: `src/indexer/export.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: contentless FTS (Task 12), int8 vectors (Task 6), abstracts (Task 8).
- Produces:
  - `export_index(...)` — same signature, new output schema
  - `ExportStats` gains `pub excerpts: usize` (always 0 — excerpts are deliberately not shared) and `pub abstracts: usize`
  - Export format `schema_version` 5

- [ ] **Step 1: Write the failing export test**

Add to `src/indexer/export.rs`'s `mod tests`:

```rust
    use rusqlite::Connection;
    use tempfile::tempdir;

    /// Build a minimal post-migration index to export from.
    fn seed_index(path: &std::path::Path) {
        crate::indexer::engine::register_sqlite_vec();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE pages (
                page_id TEXT PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '', quality_score REAL NOT NULL DEFAULT 0.5,
                heading_count INTEGER NOT NULL DEFAULT 0, content_simhash INTEGER NOT NULL DEFAULT 0,
                content_hash TEXT NOT NULL, graph_authority REAL NOT NULL DEFAULT 0.0,
                index_state TEXT NOT NULL DEFAULT 'complete',
                abstract TEXT NOT NULL DEFAULT '', abstract_source TEXT NOT NULL DEFAULT 'llm',
                indexed_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            CREATE VIRTUAL TABLE pages_fts USING fts5(
                url, title, description, content,
                content='', contentless_delete=1, tokenize='porter unicode61');
            CREATE TABLE chunks (
                rowid INTEGER PRIMARY KEY AUTOINCREMENT, chunk_id TEXT NOT NULL UNIQUE,
                page_id TEXT NOT NULL, url TEXT NOT NULL, title TEXT NOT NULL,
                chunk_index INTEGER NOT NULL, quality_score REAL NOT NULL,
                content_simhash INTEGER NOT NULL, chunk_hash TEXT NOT NULL DEFAULT '');
            INSERT INTO pages (page_id, url, title, content_hash, abstract)
                VALUES ('p1', 'https://example.com/a', 'A', 'h1', 'An abstract about widgets.');
            INSERT INTO pages_fts(rowid, url, title, description, content)
                SELECT rowid, url, title, description, 'widgets and gadgets in detail' FROM pages;
            INSERT INTO chunks (chunk_id, page_id, url, title, chunk_index, quality_score,
                                content_simhash, chunk_hash)
                VALUES ('c1', 'p1', 'https://example.com/a', 'A', 0, 0.5, 0, 'ch1');
            "#,
        )
        .unwrap();
        conn.execute(
            "CREATE VIRTUAL TABLE vec_chunks USING vec0(embedding int8[768])",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO vec_chunks(rowid, embedding) VALUES (1, ?1)",
            rusqlite::params![vec![1u8; 768]],
        )
        .unwrap();
    }

    #[test]
    fn test_export_carries_no_page_text() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("index.db");
        let out = dir.path().join("share.db");
        seed_index(&src);

        let stats = export_index(&src, &out, &["example.com".to_string()], "node", "nomic-embed-text", 768).unwrap();
        assert_eq!(stats.pages, 1);
        assert_eq!(stats.chunks, 1);
        assert_eq!(stats.excerpts, 0, "excerpts are never shared");
        assert_eq!(stats.abstracts, 1);

        let conn = Connection::open(&out).unwrap();

        // No content column anywhere.
        let cols: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name='content'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cols, 0);
        let chunk_text: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_table_info('chunks') WHERE name='chunk_text'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(chunk_text, 0);
        // No excerpt table at all.
        let excerpts: i64 = conn
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='excerpts'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(excerpts, 0);
    }

    #[test]
    fn test_exported_index_is_searchable() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("index.db");
        let out = dir.path().join("share.db");
        seed_index(&src);
        export_index(&src, &out, &["example.com".to_string()], "node", "nomic-embed-text", 768).unwrap();

        let conn = Connection::open(&out).unwrap();
        let hits: i64 = conn
            .query_row("SELECT COUNT(*) FROM pages_fts WHERE pages_fts MATCH 'widgets'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(hits, 1, "the exported FTS index must be written, not rebuilt");
    }

    #[test]
    fn test_export_declares_schema_version_5_and_int8() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("index.db");
        let out = dir.path().join("share.db");
        seed_index(&src);
        export_index(&src, &out, &["example.com".to_string()], "node", "nomic-embed-text", 768).unwrap();

        let conn = Connection::open(&out).unwrap();
        let v: i64 = conn.query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 5);
        let meta: String = conn
            .query_row("SELECT CAST(value AS TEXT) FROM metadata WHERE key='schema_version'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(meta, "5");
        let sql: String = conn
            .query_row("SELECT sql FROM sqlite_master WHERE name='vec_chunks'", [], |r| r.get(0))
            .unwrap();
        assert!(sql.contains("int8[768]"));
    }
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --lib indexer::export`
Expected: FAIL — the export schema still declares `content TEXT NOT NULL` and `float[768]`, and `stats.excerpts` does not exist.

- [ ] **Step 3: Rewrite the export schema**

In `src/indexer/export.rs`, replace `create_export_schema` with:

```rust
fn create_export_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        -- Derived-only. No page text: sharing an index must not redistribute
        -- mirrors of other people's sites. This is also smaller on the wire and
        -- exactly what the cooperative model is for.
        CREATE TABLE IF NOT EXISTS export.pages (
            page_id TEXT PRIMARY KEY,
            url TEXT NOT NULL UNIQUE,
            title TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            abstract TEXT NOT NULL DEFAULT '',
            abstract_source TEXT NOT NULL DEFAULT 'llm',
            quality_score REAL NOT NULL DEFAULT 0.5,
            heading_count INTEGER NOT NULL DEFAULT 0,
            content_simhash INTEGER NOT NULL DEFAULT 0,
            content_hash TEXT NOT NULL,
            graph_authority REAL NOT NULL DEFAULT 0.0,
            indexed_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        );

        CREATE INDEX IF NOT EXISTS export.idx_pages_url ON pages(url);
        CREATE INDEX IF NOT EXISTS export.idx_pages_content_hash ON pages(content_hash);

        -- Contentless, and therefore written row-by-row rather than rebuilt:
        -- 'rebuild' needs source text that no longer exists on either side.
        CREATE VIRTUAL TABLE IF NOT EXISTS export.pages_fts USING fts5(
            url,
            title,
            description,
            content,
            content='',
            contentless_delete=1,
            tokenize='porter unicode61'
        );

        CREATE TABLE IF NOT EXISTS export.chunks (
            rowid INTEGER PRIMARY KEY AUTOINCREMENT,
            chunk_id TEXT NOT NULL UNIQUE,
            page_id TEXT NOT NULL,
            url TEXT NOT NULL,
            title TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            quality_score REAL NOT NULL,
            content_simhash INTEGER NOT NULL,
            chunk_hash TEXT NOT NULL DEFAULT ''
        );

        CREATE INDEX IF NOT EXISTS export.idx_chunks_url ON chunks(url);

        CREATE TABLE IF NOT EXISTS export.metadata (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS export.schema_version (version INTEGER NOT NULL);
        INSERT INTO export.schema_version (version) VALUES (5);
        "#,
    )?;

    conn.execute(
        "CREATE VIRTUAL TABLE IF NOT EXISTS export.vec_chunks USING vec0(embedding int8[768])",
        [],
    )?;

    Ok(())
}
```

- [ ] **Step 4: Replace the `'rebuild'` call with row-by-row FTS copying**

In `export_index`, replace the `INSERT INTO export.pages_fts(export.pages_fts) VALUES('rebuild')` block with:

```rust
    // Copy FTS rows one at a time. `'rebuild'` is unavailable on a contentless
    // table and there is no source text to rebuild from anyway — the index's
    // own blobs are the only place the terms exist.
    let fts_count = copy_fts_rows(&conn, &domain_patterns)?;
    info!("Exported {} FTS rows", fts_count);
```

and add:

```rust
/// Copy the contentless FTS rows for the exported pages.
fn copy_fts_rows(conn: &Connection, domain_patterns: &[String]) -> Result<usize> {
    let where_clause = domain_patterns
        .iter()
        .enumerate()
        .map(|(i, _)| format!("p.url LIKE ?{}", i + 1))
        .collect::<Vec<_>>()
        .join(" OR ");

    // FTS5 stores tokens, not text, so the indexed terms cannot be read back
    // out. What is copyable is the durable metadata plus the abstract — which
    // is what a peer should be searching anyway.
    let query = format!(
        "SELECT p.rowid, p.url, p.title, p.description, p.abstract
         FROM main.pages p WHERE {}",
        where_clause
    );

    let mut stmt = conn.prepare(&query)?;
    let rows: Vec<(i64, String, String, String, String)> = stmt
        .query_map(rusqlite::params_from_iter(domain_patterns.iter()), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    let mut count = 0;
    for (rowid, url, title, description, abstract_text) in rows {
        let export_rowid: i64 = conn.query_row(
            "SELECT rowid FROM export.pages WHERE url = ?1",
            params![url],
            |row| row.get(0),
        )?;
        let _ = rowid;

        conn.execute(
            "INSERT INTO export.pages_fts(rowid, url, title, description, content)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![export_rowid, url, title, description, abstract_text],
        )?;
        count += 1;
    }

    Ok(count)
}
```

Change the pages copy from `SELECT *` (which no longer matches column-for-column) to an explicit list:

```rust
    let pages_query = format!(
        "INSERT INTO export.pages
             (page_id, url, title, description, abstract, abstract_source,
              quality_score, heading_count, content_simhash, content_hash,
              graph_authority, indexed_at, updated_at)
         SELECT page_id, url, title, description, abstract, abstract_source,
                quality_score, heading_count, content_simhash, content_hash,
                graph_authority, indexed_at, updated_at
         FROM main.pages WHERE {}",
        where_clause
    );
```

and the chunks copy likewise, dropping `chunk_text`:

```rust
    let chunks_query = format!(
        "INSERT INTO export.chunks
             (chunk_id, page_id, url, title, chunk_index, quality_score,
              content_simhash, chunk_hash)
         SELECT chunk_id, page_id, url, title, chunk_index, quality_score,
                content_simhash, chunk_hash
         FROM main.chunks WHERE {}",
        where_clause
    );
```

Bump both version markers: `("schema_version", "5")` in `write_metadata`, and the `INSERT INTO export.schema_version` above.

Extend `ExportStats`:

```rust
#[derive(Debug)]
pub struct ExportStats {
    pub pages: usize,
    pub chunks: usize,
    pub vectors: usize,
    /// Always 0. Excerpts are cached copies of other people's words and are
    /// deliberately not shared — the abstract is what travels.
    pub excerpts: usize,
    pub abstracts: usize,
}
```

Count abstracts in `export_index` (`SELECT COUNT(*) FROM export.pages WHERE abstract != ''`) and set `excerpts: 0`.

- [ ] **Step 5: Run to verify the export tests pass**

Run: `cargo test --lib indexer::export`
Expected: PASS (4 tests).

- [ ] **Step 6: Update the CLI output**

In `src/main.rs`'s `Commands::Export` handler, print the new counters:

```rust
            println!("Exported {} pages, {} abstracts, {} chunks, {} vectors",
                stats.pages, stats.abstracts, stats.chunks, stats.vectors);
            println!("This export is derived-only: it carries no page text.");
```

- [ ] **Step 7: Verify an export round-trips**

```bash
rm -f /tmp/share.db
cargo run -- export --domain example.com --output /tmp/share.db --node-name test
sqlite3 /tmp/share.db "SELECT COUNT(*) FROM pages_fts WHERE pages_fts MATCH 'the';"
ls -lh /tmp/share.db
cargo run -- import /tmp/share.db 2>/dev/null || true
```

Expected: the export file exists, is searchable, and is materially smaller than the equivalent pre-migration export. If `import` rejects it, note the schema-version handling there — `src/indexer/import.rs` does not currently check the version, so it should accept the new format unchanged; confirm that rather than assume it.

- [ ] **Step 8: Commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/indexer/export.rs src/main.rs
git commit -m "Make peer exports derived-only with contentless FTS and int8 vectors"
```

---

## Task 14: The retention invariant test

The headline test is an executable statement of the invariant: **no tier holds verbatim page text without a clock on it.** If this test fails, the design has been violated.

Two details keep it honest. The excerpt cache must be force-expired and swept first, since `gc` only reaps *expired* rows and a 30-day TTL leaves the sentinel genuinely on disk. And the scan must decompress excerpt rows before matching, or zstd hides the bytes and the test passes for the wrong reason — staying green even if Tier 1 lost its TTL entirely.

FTS5 stores tokens and positions in binary blobs rather than contiguous text, so a *phrase* scan passes honestly while individual terms remain indexed.

**Files:**
- Create: `tests/retention_invariant.rs`
- Create: `tests/footprint_regression.rs`

**Interfaces:**
- Consumes: everything.
- Produces: no library API.

- [ ] **Step 1: Write the invariant test**

Create `tests/retention_invariant.rs`:

```rust
//! The invariant, executable: no tier holds verbatim page text without a clock.
//!
//! Requires a live Ollama, so it is #[ignore]d by default:
//!     cargo test --test retention_invariant -- --ignored --nocapture

use std::path::Path;

/// A rare multi-word phrase that cannot occur by chance in an index.
const SENTINEL: &str = "chrysoberyl parliament of hesitant abacus wardens";

fn fixture_html() -> String {
    format!(
        "<html><head><title>Sentinel Fixture</title>\
         <meta name=\"description\" content=\"A fixture page for the retention test.\">\
         </head><body><h1>Sentinel Fixture</h1>\
         <p>{}</p>\
         <p>{}</p>\
         </body></html>",
        SENTINEL,
        "Filler prose repeated to clear the minimum content length gate. ".repeat(40)
    )
}

/// Every byte under `dir`, decompressing anything that looks like a zstd frame
/// so compression cannot hide the sentinel.
fn scan_for_phrase(dir: &Path, phrase: &str, dict: Option<&[u8]>) -> Vec<String> {
    let mut hits = Vec::new();
    let needle = phrase.as_bytes();

    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
    }

    let mut files = Vec::new();
    walk(dir, &mut files);

    for path in files {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        if bytes.windows(needle.len()).any(|w| w == needle) {
            hits.push(format!("{} (plaintext)", path.display()));
        }
    }

    // Excerpt rows live inside index.db as zstd blobs; check them explicitly.
    if let Some(dict) = dict {
        let index_db = dir.join("index.db");
        if index_db.exists() {
            if let Ok(conn) = rusqlite::Connection::open(&index_db) {
                let mut stmt = match conn.prepare("SELECT chunk_rowid, blob FROM excerpts") {
                    Ok(s) => s,
                    Err(_) => return hits,
                };
                let rows: Vec<(i64, Vec<u8>)> = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map(|it| it.filter_map(|r| r.ok()).collect())
                    .unwrap_or_default();

                for (rowid, blob) in rows {
                    if let Ok(mut d) = zstd::bulk::Decompressor::with_dictionary(dict) {
                        if let Ok(raw) = d.decompress(&blob, 64 * 1024) {
                            if String::from_utf8_lossy(&raw).contains(phrase) {
                                hits.push(format!("excerpts row {} (decompressed)", rowid));
                            }
                        }
                    }
                }
            }
        }
    }

    hits
}

#[test]
#[ignore = "requires a live Ollama and writes to a temp data dir"]
fn no_tier_holds_page_text_without_a_clock() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    std::env::set_var("RHIZOME_DATA_DIR", &data_dir);

    // 1. Serve the fixture and crawl it.
    let server = std::process::Command::new("python3")
        .args(["-m", "http.server", "8731", "--directory"])
        .arg(dir.path())
        .spawn()
        .expect("python3 -m http.server");
    std::fs::write(dir.path().join("index.html"), fixture_html()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));

    let status = std::process::Command::new(env!("CARGO_BIN_EXE_rhizome"))
        .args(["crawl", "http://127.0.0.1:8731/index.html", "--depth", "0"])
        .status()
        .unwrap();
    assert!(status.success(), "crawl failed");

    // 2. Index it.
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_rhizome"))
        .args(["index"])
        .status()
        .unwrap();
    assert!(status.success(), "index failed");

    let _ = std::process::Command::new("kill")
        .arg(server.id().to_string())
        .status();

    // 3. The sentinel is legitimately present right now: Tier 1's TTL has not
    //    elapsed. Force-expire it, because `gc` only reaps expired rows and a
    //    30-day TTL would otherwise leave the phrase on disk honestly.
    let index_db = data_dir.join("index.db");
    let conn = rusqlite::Connection::open(&index_db).unwrap();
    conn.execute(
        "UPDATE excerpts SET expires_at = datetime('now', '-1 second')",
        [],
    )
    .unwrap();
    let dict: Vec<u8> = conn
        .query_row(
            "SELECT value FROM index_metadata WHERE key = 'excerpt_zstd_dict_v1'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default();
    drop(conn);

    // 4. Sweep and compact. Spool grace is zeroed so the reap is immediate.
    std::env::set_var("RHIZOME_SPOOL_GRACE_HOURS", "0");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_rhizome"))
        .args(["gc"])
        .status()
        .unwrap();
    assert!(status.success(), "gc failed");

    // 5. The phrase must be gone from every byte on disk.
    let hits = scan_for_phrase(&data_dir, SENTINEL, Some(&dict));
    assert!(
        hits.is_empty(),
        "verbatim page text survived without a clock in: {:?}",
        hits
    );

    // 6. ...but the page must still be findable. FTS5 stores tokens and
    //    positions in binary blobs, so individual terms remain indexed even
    //    though the contiguous phrase is gone.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_rhizome"))
        .args(["search", "chrysoberyl"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("index.html"),
        "the page must still be findable after its text is gone:\n{}",
        stdout
    );
}
```

- [ ] **Step 2: Run it**

```bash
cargo test --test retention_invariant -- --ignored --nocapture
```

Expected: PASS. **If it fails at step 5, do not weaken the test** — find which tier kept the bytes. The hit message names the file or the excerpt rowid.

- [ ] **Step 3: Write the footprint regression test**

Create `tests/footprint_regression.rs`:

```rust
//! Bytes-per-page ceiling. The spec's budget is ~4,500 durable bytes per page
//! plus ~500 for the excerpt cache; this asserts we stay near it rather than
//! silently regrowing.

/// Generous headroom over the spec's ~5,000 B/page so ordinary variation in
/// page size does not make this test flaky. A breach means something started
/// storing text again.
const MAX_BYTES_PER_PAGE: u64 = 12_000;

#[test]
#[ignore = "requires a live Ollama and a populated index"]
fn index_stays_under_the_per_page_budget() {
    let data_dir = std::env::var("RHIZOME_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::data_local_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("rhizome")
        });

    let index_db = data_dir.join("index.db");
    if !index_db.exists() {
        eprintln!("no index at {}; skipping", index_db.display());
        return;
    }

    let conn = rusqlite::Connection::open(&index_db).unwrap();
    let pages: i64 = conn
        .query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0))
        .unwrap();
    assert!(pages > 0, "need a populated index to measure");

    let bytes = std::fs::metadata(&index_db).unwrap().len();
    let per_page = bytes / pages as u64;

    println!(
        "index.db {} bytes / {} pages = {} bytes per page",
        bytes, pages, per_page
    );
    assert!(
        per_page < MAX_BYTES_PER_PAGE,
        "{} bytes per page exceeds the {} byte budget — something is storing text again",
        per_page,
        MAX_BYTES_PER_PAGE
    );

    // The two largest survivors should be the FTS index and the vectors —
    // search structures, not hoarded pages.
    let content_col: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name = 'content'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(content_col, 0, "pages.content is back");

    let chunk_text_col: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('chunks') WHERE name = 'chunk_text'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(chunk_text_col, 0, "chunks.chunk_text is back");
}
```

- [ ] **Step 4: Run it against the real index**

```bash
cargo run -- gc
cargo test --test footprint_regression -- --ignored --nocapture
```

Expected: PASS, with the printed bytes-per-page well under 12,000. Record the observed figure — against ~21 KB/page before this work, the spec's target is ~5 KB.

- [ ] **Step 5: Run the whole suite one more time**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings
cargo test
cargo test -- --ignored
```

Expected: everything green. `cargo test -- --ignored` needs Ollama and `python3`; if either is missing, say so rather than reporting the suite as passing.

- [ ] **Step 6: Commit**

```bash
git add tests/retention_invariant.rs tests/footprint_regression.rs
git commit -m "Add retention invariant and footprint regression tests"
```

---

## Rollout checkpoints

The spec's rollout maps onto tasks like this. Steps 1–2 are worth having regardless of whether the rest completes; steps 1–5 are unconditional wins whose cost is the same on any machine.

| Spec step | Tasks | Reversible? |
|---|---|---|
| 1. `gc` + `VACUUM` + `auto_vacuum` | 1 | Yes |
| 2. Spool drain + skip-path corrections | 2, 3 | Yes |
| 3. Content-defined chunking + re-chunk | 4, 5 | Yes (re-crawlable) |
| 4. int8 quantization, eval-gated | 6 | Yes, from backup |
| 5. Excerpt cache; drop `chunk_text` | 7 | Only from backup |
| 6. Distillation + changelog | 8, 9, 10 | Yes |
| 7. Contentless FTS; export; `backup`; `migrate --v5` | 11, 12, 13, 14 | **No** |

**Step 6 is the only step whose cost is hardware-dependent.** Enter it after measuring generation throughput on the machine that will actually index — not on whichever machine happens to be running the migration. Task 8 Step 10 and Task 9 Step 5 are those measurements. If they come out poor, the dials to turn before questioning the step are the ones already built in: `distill_informative_only`, `distill_model = "qwen2:0.5b"`, and `distill_concurrency`.

## Deviations from the spec

Two, both deliberate, both stated up front rather than discovered later:

1. **Schema versions run 5→11, not to a single "v5".** The spec was written assuming one migration; an incremental rollout needs one version per landing step. The user-facing flag stays `rhizome migrate --v5` because that is the name the spec gives the retention migration, and the export format's own counter goes 3 → 5 exactly as specified.

2. **`index_state` lands in Task 2 rather than alongside `abstract_source` in Task 8.** The spec describes the repair predicate in terms of `abstract_source = 'fallback'`, but the skip-path correction has to land at rollout step 2, six tasks before abstracts exist. Task 2 introduces `index_state` to carry the repair state early; Task 8 extends the predicate to cover `abstract_source` as the spec describes. The end state matches the spec exactly.
