# Ephemeral Content Retention

**Date:** 2026-08-15
**Status:** Approved design, not yet implemented

## Problem

Rhizome stores every page it crawls, forever, in three shapes. Nothing is
ever pruned, expired, or vacuumed. The project's purpose is a cooperative
search index, but its disk behavior is that of a web archive: it accumulates
verbatim copies of other people's sites and keeps them indefinitely.

Measured on a live install with 45 pages indexed:

| Store | Size | Contents | Pruned? |
|---|---|---|---|
| `crawl.db` | 48 MB | 45 URL rows, robots cache | No — 12,104 of 12,121 pages are freelist |
| `raw/` | 260 KB | Full HTML, content-addressed | No — written at crawl, read at index, never deleted |
| `index.db` | 4.1 MB | `pages.content`, `chunks.chunk_text`, 105 embeddings, FTS, graph | No |

Per page that is roughly 5.8 KB of raw HTML, 3.2 KB of extracted text in
`pages.content`, another 3.6 KB of the same text re-copied into
`chunks.chunk_text`, and ~7 KB of embeddings — about 21 KB per page, of
which the text is stored three times.

Two goals are in tension, and the design must serve both:

1. **Do not hoard copies.** Verbatim page content should exist only as long
   as it takes to derive signal from it.
2. **Do not depend on the live web.** Sites go down and pages change. What
   Rhizome learned from a page must survive the page.

## Resolution

An excerpt is a copy; a machine-written abstract of a page is a derived work.
The durable layer stops being *their words held indefinitely* and becomes
*our notes about their page, held indefinitely*. Verbatim text becomes a
genuine cache with a clock on it, and when it expires — or when the site
dies — snippets fall back to the distillate rather than to nothing.

Content decays into knowledge.

This is enabled by machinery that already exists: `engine.rs:380` runs an
optional per-page local-LLM triage pass with `qwen2:1.5b`. Distillation
extends that stage rather than introducing a new subsystem.

## Design

### Storage tiers

Three tiers, distinguished by who owns the deletion.

**Tier 0 — Spool (`raw/`), lifetime minutes to hours.** Raw HTML stays where
it is, written by the crawler and read by the indexer, but the indexer
deletes each file once that page indexes successfully. `raw/` becomes
O(unindexed backlog) rather than O(corpus). Crawl speed is untouched: the
crawler still never waits on the indexer.

**Tier 1 — Excerpt cache, lifetime TTL (default 30 days).** One
zstd-compressed 300-character excerpt per chunk, sized for display rather
than reconstruction — search already truncates to 200 characters
(`search.rs:122`). Because it is bounded per chunk, a 40 KB essay and a 2 KB
note cost the same.

**Tier 2 — Durable knowledge, forever.** Per page: URL, title, meta
description, a ~600-character LLM-written abstract, entities, link-graph
edges, simhash, quality score, changelog. Per chunk: an int8-quantized
embedding and the contentless FTS index.

The invariant: **no tier holds verbatim page text without a clock on it.**
Tier 0 expires on index, Tier 1 on TTL, Tier 2 never contained any.

| | today | proposed |
|---|---|---|
| raw HTML | forever | until indexed (+ grace) |
| full text (`pages.content`) | forever | never written |
| chunk text | forever | 300-char excerpt, 30d TTL |
| embeddings | f32, forever | int8, forever |
| abstract / entities / graph | — / forever | forever |

### Components

Bundled SQLite is 3.46 (libsqlite3-sys 0.30.1), so FTS5
`contentless_delete=1` — required to re-crawl a page in a contentless index —
is available. sqlite-vec 0.1.7 supports `int8[768]` natively.

**`crawler/storage.rs` → spool semantics.** `ContentStorage` keeps
content-addressing and gains `delete(hash)` and `gc(older_than)`. Smallest
change in the design, largest effect.

**`indexer/fts.rs` → schema v5.** Drop `pages.content`. `pages_fts` moves
from `content='pages'` to `content='', contentless_delete=1`.
`index_document` still receives extracted text; it passes through the
tokenizer instead of landing in a column. BM25 ranking is unaffected.

**`indexer/distill.rs` (new).** `(title, headings, text) → Abstract`,
Ollama-backed via the existing `triage_model` config. The no-Ollama fallback
is deliberately not extractive: it composes the page's own `<meta
description>` — the summary the site published for this purpose — with its
heading outline. The degraded path never falls back to a scraped excerpt.

**`indexer/excerpt.rs` (new).** `put` / `get` / `sweep`. zstd-compressed,
`expires_at` per row. Adds one dependency (`zstd`).

**`indexer/vec_store.rs` → int8.** `vec_chunks` becomes `int8[768]` with
fixed symmetric [-1, 1] quantization; `nomic-embed-text` emits normalized
vectors, so no per-vector scale is stored. 3072 → 768 bytes per chunk.

**`indexer/search.rs` → snippet resolution chain.** Excerpt cache →
abstract → meta description → title. Every result shows something; what it
shows ages from their words to ours.

**`indexer/export.rs` → derived-only.** Drops `content` from the export
schema. Today `export.rs:160` ships `pages.content` to peers, meaning
sharing an index redistributes mirrors of other people's sites. Derived-only
exports are smaller on the wire and a more defensible thing to hand a friend.

**`main.rs` → `rhizome gc`.** Sweeps spool orphans and expired excerpts,
runs `VACUUM`, sets `auto_vacuum=incremental`.

**Accepted loss:** contentless FTS5 cannot do `snippet()`, so keyword hits
lose SQLite term highlighting and use the same resolution chain.

### Data flow

**First crawl.** Unchanged: fetch → write spool → record `content_hash` in
the frontier. The spider never touches Ollama and never embeds.

**Indexing** (one page, one transaction): read spool → extract → simhash →
Stage A heuristic → Stage B triage → chunk → embed → quantize → write FTS,
vectors, entities, graph → put excerpts → distill → commit → delete spool
file.

Distillation is inline rather than queued, and the ordering is forced:
deferring it would require keeping the text until the queue drains, which is
the retention being eliminated. The text is already in memory at that
instant, so the abstract costs one LLM call and zero additional disk.
**Deferral requires retention; therefore distill now.** The cost lands on the
indexer, which is already decoupled from the spider, so spidering stays fast.

If Ollama is unavailable the fallback abstract is written and the row marked
`abstract_source='fallback'`; a later re-crawl upgrades it.

**Re-crawl, unchanged page.** The frontier already stores `content_hash`.
Identical hash → skip indexing entirely, delete the spool file immediately.
No extraction, no embedding, no LLM. On re-crawls of mostly-static sites this
is the common case, making crawls faster because of this design rather than
despite it.

**Re-crawl, changed page.** Index normally, but compare per-chunk hashes
against stored ones and re-embed only changed chunks. A page with one edited
paragraph costs one embedding instead of forty.

**Change capture without the old copy.** Describing what changed normally
requires both versions, and the old one is deliberately gone. The old
*abstract* serves instead: feed the previous abstract plus the new text to
the same small model to get a delta note. A page's history becomes dated
entries:

```
2026-03-14  indexed         "Rust async runtime comparison; covers tokio, async-std, smol"
2026-06-02  changed (0.31)  "async-std section replaced with a deprecation notice"
2026-08-11  changed (0.08)  "benchmark numbers refreshed; conclusions unchanged"
```

A durable record of how a page evolved, in our words, with no version of the
page retained — and a source of recency and volatility signals the current
index lacks. The changelog is append-only and ~100 bytes per observation, but
it is the one structure that grows with time rather than corpus size, so it
is capped at the most recent 20 entries per page plus the first.

### Failure modes

**Rebuilding is no longer possible locally.** Today `raw/` is a safety net:
corrupt `index.db` and you can re-index from disk. Afterward the index is the
primary record and the only fallback is the live web. Contentless FTS5 makes
this concrete — `INSERT INTO pages_fts(pages_fts) VALUES('rebuild')` requires
content. This is the real price of the design. Mitigation: `rhizome export`
becomes a backup mechanism, not only a sharing one.

**Spool deletion.** Delete only after the index transaction commits.
`retention.spool_grace_hours` (default 24) keeps successfully-indexed files
briefly so an extraction bug can be re-run without re-crawling; it is bounded
by crawl rate, not corpus size, and it is a clock, so the invariant holds.
`--keep-spool` disables reaping for debugging.

**Partial index failure.** If Ollama dies mid-run the page indexes FTS-only,
keeps its spool file, and is marked for retry — never silently committed as
complete. `IndexTier::FtsOnly` exists; this adds a distinct retry state so
degraded pages surface in `rhizome list` rather than becoming a quiet hole in
vector recall.

**GC safety.** A spool file is reaped only when its hash is referenced by a
page committed to the index, or when it is an orphan older than the grace
period with no frontier row awaiting it. Never reap on a size threshold —
pressure-based deletion loses the one page that mattered.

**Quantization regression.** int8 ships behind the eval harness: if recall@10
on the existing corpus drops more than a set margin, migration refuses.

**Migration is one-way and destructive.** It therefore distills before it
deletes: for each existing page, generate the abstract from the content still
present, then drop the column. The existing corpus converts into knowledge
rather than merely losing its text. Runs as explicit `rhizome migrate --v5`,
refuses without a prior `rhizome export`, and warns if Ollama is unavailable
(every page would land on a fallback abstract).

### Footprint

| durable, per page | bytes |
|---|---|
| FTS5 index | ~1,300 |
| embeddings (2.3 chunks × 768 B int8) | ~1,800 |
| abstract | ~600 |
| metadata (url, title, description, simhash, scores) | ~300 |
| entities + link edges | ~300 |
| changelog (capped at 20) | ~200 |
| **durable total** | **~4,500** |
| excerpt cache (30-day, zstd) | ~400 |

Against ~21 KB/page today this is ~4.3× smaller: 100k pages goes from ~2.1 GB
to ~470 MB. The two largest survivors are the FTS index and the vectors,
meaning disk is occupied by search structures rather than hoarded pages.
Binary quantization with an int8 rerank pass is the next lever if another
~1.5 KB/page is wanted later, once int8 has been measured.

### Testing

The headline test is an executable statement of the invariant: crawl a
fixture page containing a rare multi-word sentinel phrase, index it, run
`gc`, then scan every byte in the data directory — files and raw SQLite pages
alike — and assert the phrase does not appear. FTS5 stores tokens and
positions in binary blobs rather than contiguous text, so this passes
honestly for a phrase while individual terms remain indexed. If this test
fails, the design has been violated.

Around it:

- Unit: spool delete/GC ordering, excerpt TTL sweep, int8 round-trip error
  bounds, no-Ollama fallback abstract composition, changelog cap.
- Change capture: a v1→v2 fixture asserting a one-paragraph edit produces a
  changelog entry and triggers exactly one re-embed. `wiremock` is already a
  dev-dependency, so embed calls are countable.
- Eval: recall@10 and MRR on the existing corpus, measured before and after
  int8 quantization and before and after contentless FTS.
- Footprint regression: index a fixture corpus, assert bytes-per-page stays
  under threshold.

### Rollout

Ordered by increasing irreversibility; each step ships independently.

1. `rhizome gc` + `VACUUM` + `auto_vacuum=incremental` — no schema change,
   reclaims 48 MB immediately
2. Spool drain-on-index, with grace period
3. int8 quantization, gated on eval
4. Excerpt cache; drop `chunk_text`
5. Contentless FTS; drop `pages.content`; `migrate --v5`
6. Distillation + changelog

Steps 1–2 are worth having regardless of whether the rest is completed.

## Configuration

New keys under `[index.retention]`:

| key | default | meaning |
|---|---|---|
| `spool_grace_hours` | 24 | keep indexed spool files this long |
| `excerpt_ttl_days` | 30 | excerpt cache lifetime |
| `excerpt_chars` | 300 | per-chunk excerpt size |
| `changelog_max_entries` | 20 | per-page changelog cap |
| `enable_distillation` | true | write LLM abstracts at index time |
