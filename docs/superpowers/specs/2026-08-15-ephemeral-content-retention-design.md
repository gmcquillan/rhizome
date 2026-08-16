# Ephemeral Content Retention

**Date:** 2026-08-15
**Status:** Approved design, not yet implemented
**Revised:** 2026-08-15 after code review — see Revision notes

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

**Tier 0 — Spool (`raw/`), lifetime bounded by the indexing backlog.** Raw
HTML stays where it is, written by the crawler and read by the indexer, but
the indexer deletes each file once that page indexes successfully. `raw/`
becomes O(unindexed backlog) rather than O(corpus). Crawl speed is untouched:
the crawler still never waits on the indexer.

The spool bound is not a constant. It is a function of indexer throughput
divided by crawler throughput, and that ratio is hardware-dependent (see
Hardware). Two regimes, both real:

- **CPU-bound host** (measured: AMD Ryzen AI 9 HX 370, 24 threads, no
  discrete GPU). Indexing costs ~2.2 s/page — ~1.53 s distill
  (`qwen2:1.5b`, 3.2 KB in / 51 tok out, 61 tok/s generation) plus ~0.68 s
  embed (`nomic-embed-text`, 2.3 chunks/page at 0.297 s each) — or ~0.45
  pages/s against a crawler default of 1.5 pages/s. The indexer is ~3.5×
  slower than the spider, so the backlog approximates the entire crawl:
  100k pages is ~18 h of crawling against ~64 h of indexing, the spool peaks
  near ~600 MB, and it drains over days rather than hours. That is still far
  better than today's 2.1 GB held *permanently* — the spool is a transient
  whose bytes leave — but it is the honest number.
- **GPU host** (the intended indexing machine: NVIDIA RTX 5070 Ti).
  `qwen2:1.5b` is 934 MB and fits VRAM many times over, so generation runs
  several times faster than the measured 61 tok/s. Per-page indexing
  plausibly drops to a few tenths of a second, the indexer outruns the
  1.5 pages/s crawler, and the spool genuinely stays at minutes.

The mitigations below (triage gating, a smaller distill model, concurrent
Ollama requests) each close most of the CPU-host gap on their own; they are
part of the design rather than a later fix.

**Tier 1 — Excerpt cache, lifetime TTL (default 30 days).** One
zstd-compressed 300-character excerpt per chunk, sized for display rather
than reconstruction — search already truncates to 200 characters
(`search.rs:122`). Because it is bounded per chunk, a 40 KB essay and a 2 KB
note cost the same. Compression uses a **shared zstd dictionary** trained
once on a sample of excerpts and stored in a metadata row; independent
300-byte frames do not compress meaningfully without one.

**Tier 2 — Durable knowledge, forever.** Per page: URL, title, meta
description, a ~600-character LLM-written abstract, entities, link-graph
edges, simhash, quality score, changelog. Per chunk: an int8-quantized
embedding, a content hash, and the contentless FTS index.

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
content-addressing and gains `delete(hash)` and `gc(older_than)`. Because
the store is content-addressed and deduplicating (`storage.rs:28` writes only
if the path is absent), N URLs with identical bodies share one spool file, so
`delete(hash)` must not unlink while another frontier row still awaits that
hash. Deletion is therefore conditional on no pending or in-flight frontier
row referencing it.

**`indexer/chunker.rs` → content-defined boundaries.** The current chunker is
a fixed-stride sliding window (`chunker.rs:38-77`: `start =
find_good_start(text, start + step)`), so chunk edges are position-derived
and editing one paragraph shifts every subsequent boundary. Replace with
rolling-hash (Gear/Rabin) boundaries with min/max chunk sizes, so an edit
perturbs only its local chunk. This is what makes incremental re-embedding
real; without it, per-chunk hashing buys nothing. Chunk IDs change, so the
migration re-chunks and re-embeds the existing corpus.

**`indexer/fts.rs` → schema v5.** Drop `pages.content`. `pages_fts` moves
from `content='pages'` to `content='', contentless_delete=1`. This is not a
one-line change: the external-content triggers at `fts.rs:237-253` must go
(the six-argument `VALUES('delete', OLD.rowid, ...)` form is illegal under
`contentless_delete=1`, and insert triggers cannot read a dropped column), so
`index_document` writes `pages_fts` directly. `rebuild_fts` (`fts.rs:467`)
and the init-time `'rebuild'` (`fts.rs:259`) are unsupported on contentless
tables and are removed; `get_stats` (`fts.rs:455`) loses its
`SUM(LENGTH(content))` and reports indexed-term counts instead. BM25 ranking
is unaffected — the index itself is unchanged.

**`indexer/distill.rs` (new).** `(title, headings, text) → Abstract`,
Ollama-backed via a dedicated `distill_model` config key (defaulting to the
existing `triage_model`). The no-Ollama fallback is deliberately not
extractive: it composes the page's own `<meta description>` — the summary the
site published for this purpose — with its heading outline. The degraded path
never falls back to a scraped excerpt.

Three throughput controls are part of the component, not later tuning:

- **Triage gating.** LLM distillation runs only for pages Stage B classifies
  as `ContentClass::Informative` (`ollama.rs:313`). `Discussion`, `Data`, and
  `Dross` pages take the free meta-description-plus-headings composition — the
  same path as the no-Ollama fallback, but recorded as
  `abstract_source='triage_gated'` rather than `'fallback'` so it is not
  mistaken for a degraded page needing repair. This is also the *right*
  behavior on the merits: a forum thread or a table of numbers has no thesis
  for a 600-character abstract to state. `Informative` is a minority of a
  typical crawl, so this removes most distill calls outright.
- **Model choice.** `distill_model` is configurable and `qwen2:0.5b` is a
  supported setting (already pulled locally). Roughly a third the parameters
  of `qwen2:1.5b` for a summarization task that is far easier than the
  reasoning the model is otherwise capable of.
- **Concurrency.** The indexer issues Ollama requests concurrently across
  pages up to `distill_concurrency` (default 4) rather than one blocking call
  per page. Ollama serves parallel requests, and the calls are I/O waits from
  the indexer's perspective; this does not touch the write transaction, which
  stays short and serialized.

Any one of the three closes most of the CPU-host gap; together they should
remove it. All three are also harmless on a GPU host, where the cost was
never binding.

**`indexer/excerpt.rs` (new).** `put` / `get` / `sweep`. zstd with the shared
dictionary, `expires_at` per row. Adds one dependency (`zstd`).

**`indexer/vec_store.rs` → int8.** `vec_chunks` becomes `int8[768]`.
Quantization is **per-dimension**, using scales calibrated from a sample at
migration time and stored once in a metadata row (768 f32 ≈ 3 KB total).
A fixed symmetric [-1, 1] range would be wrong: `nomic-embed-text` emits
L2-normalized vectors whose components run ~1/√768 ≈ 0.036, so a [-1,1] step
of 2/255 ≈ 0.0078 uses roughly ±5 of 127 available levels — about three
effective bits. Normalization bounds the range; it does not fill it.

**`indexer/search.rs` → snippet resolution chain.** Excerpt cache →
abstract → meta description → title. Every result shows something; what it
shows ages from their words to ours.

**`indexer/export.rs` → derived-only.** Dropping `content` from the export
schema breaks `export.rs:65`, which rebuilds the exported FTS index via
`VALUES('rebuild')`. The export path therefore gets its own contentless FTS
written row-by-row rather than rebuilt, an `int8[768]` vec table
(`export.rs:230`), and `schema_version` bumped from 3 to 5 (`export.rs:224`).
Today's export ships `pages.content` to peers, meaning sharing an index
redistributes mirrors of other people's sites; derived-only exports are
smaller on the wire and a more defensible thing to hand a friend.

**`main.rs` → `rhizome gc` and `rhizome backup`.** `gc` sweeps spool orphans
and expired excerpts, runs `VACUUM`, sets `auto_vacuum=incremental`.
`backup` is `VACUUM INTO <path>` (see Failure modes).

**Accepted losses.** Two, both in snippet quality. Contentless FTS5 cannot do
`snippet()`, so keyword hits lose SQLite term highlighting. And the cached
excerpt is chunk-leading rather than query-responsive: for a 1,500-character
chunk whose matched term appears at character 900, the displayed excerpt is
the chunk's opening text, unhighlighted. Snippets become an indication of
what the chunk is about rather than a view of the match.

### Data flow

**First crawl.** Unchanged: fetch → write spool → record `content_hash` in
the frontier. The spider never touches Ollama and never embeds.

**Indexing** (one page): read spool → extract → simhash → Stage A heuristic →
Stage B triage → chunk → embed → quantize → distill → **open write
transaction** → write FTS, vectors, entities, graph, excerpts, abstract →
commit → delete spool file.

Distillation happens inline rather than in a deferred queue, and the ordering
is forced: deferring it would require keeping the text until the queue
drains, which is the retention being eliminated. The text is already in
memory at that instant, so the abstract costs one LLM call and zero
additional disk. **Deferral requires retention; therefore distill now.** But
"now" means before the text leaves memory, *not* inside the write
transaction — a multi-second Ollama call holding the SQLite write lock would
block the crawler's frontier updates and risk `SQLITE_BUSY`. Distill first,
then open a short transaction. The cost lands on the indexer, which is
already decoupled from the spider, so spidering stays fast.

Distillation is also gated on triage: only `Informative` pages reach the
model, the rest composing their abstract from meta description and headings
(`abstract_source='triage_gated'`). Since Stage B has already run by that
point in the pipeline, the gate costs nothing to evaluate.

If Ollama is unavailable the fallback abstract is written and the row marked
`abstract_source='fallback'`. The two non-LLM sources are distinguished
deliberately: `'fallback'` means *degraded, retry later* and makes the page
eligible for repair on the next index run; `'triage_gated'` means *this is the
intended abstract for this page* and is terminal.

**Re-crawl, unchanged page.** Identical `content_hash` → skip indexing
entirely and delete the spool file immediately. No extraction, no embedding,
no LLM.

Two corrections to the existing skip check (`engine.rs:320`) are required for
this design, because it currently returns early on
`is_indexed(content_hash)` alone:

- The skip must not fire for rows needing repair — `abstract_source =
  'fallback'` or a pending embed retry — or a page indexed while Ollama was
  down keeps its degraded abstract permanently, since only a change to the
  *site* would ever re-trigger indexing. The retry states are unreachable
  otherwise.
- `is_indexed` matches on `content_hash` alone, so a second URL serving
  byte-identical content is treated as already indexed and never gets its own
  row. It must key on `(url, content_hash)`. This is a pre-existing bug, but
  it becomes load-bearing here: shared spool files and per-URL abstracts both
  depend on distinct URLs getting distinct rows.

**Re-crawl, changed page.** Index normally, but compare per-chunk content
hashes against stored ones and re-embed only the chunks that actually
changed. With content-defined boundaries a page with one edited paragraph
costs one embedding instead of forty; with the current fixed-stride chunker
it would cost forty, which is why the chunker change is in scope.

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
index lacks. The changelog is append-only at ~100 bytes per observation, and
it is the one structure that grows with time rather than corpus size, so it
is capped at the 10 most recent entries per page plus the first.

### Failure modes

**Rebuilding is no longer possible from derived data.** Today `raw/` is a
safety net: corrupt `index.db` and you can re-index from disk. Afterward the
index is the primary record. Contentless FTS5 makes this concrete —
`INSERT INTO pages_fts(pages_fts) VALUES('rebuild')` requires content, so a
damaged FTS index cannot be regenerated from anything Rhizome still holds.

The mitigation is `rhizome backup` = `VACUUM INTO <path>`, which copies the
database including the FTS index's own bytes, and so restores something that
cannot be recomputed. The peer export explicitly does **not** serve this
purpose: it is derived-only and contains no page text, so it could not
rebuild an FTS index either. Backup and sharing are separate operations with
separate outputs.

**Spool deletion.** Delete only after the index transaction commits, and only
when no other frontier row awaits that hash (see Components).
`retention.spool_grace_hours` (default 24) keeps successfully-indexed files
briefly so an extraction bug can be re-run without re-crawling; it is bounded
by crawl rate, not corpus size, and it is a clock, so the invariant holds.
`--keep-spool` disables reaping for debugging.

**Partial index failure.** If Ollama dies mid-run the page indexes FTS-only,
keeps its spool file, and is marked for retry — never silently committed as
complete. `IndexTier::FtsOnly` exists; this adds a distinct retry state,
which is only reachable given the skip-path correction above, so degraded
pages surface in `rhizome list` rather than becoming a quiet hole in vector
recall.

**GC safety.** A spool file is reaped only when its hash is referenced by a
page committed to the index and no other frontier row awaits it, or when it
is an orphan older than the grace period. Never reap on a size threshold —
pressure-based deletion loses the one page that mattered.

**Quantization regression.** int8 ships behind the eval harness: if recall@10
on the existing corpus drops more than a set margin, migration refuses.

**Migration is one-way and destructive.** It therefore derives everything
that needs text *before* dropping the text — see the rollout ordering, which
exists for this reason. `rhizome migrate --v5` refuses without a prior
`rhizome backup`, and warns if Ollama is unavailable (every page would land
on a fallback abstract, and per the skip-path rules those pages would then
need an explicit repair pass rather than a re-crawl).

### Footprint

| durable, per page | bytes |
|---|---|
| FTS5 index | ~1,300 |
| embeddings (2.3 chunks × 768 B int8) | ~1,800 |
| abstract | ~600 |
| metadata (url, title, description, simhash, scores) | ~300 |
| entities + link edges | ~300 |
| per-chunk content hashes | ~20 |
| changelog (typical 2 entries; ~1,100 at the cap) | ~200 |
| **durable total (typical)** | **~4,500** |
| excerpt cache (30-day, zstd + shared dictionary) | ~500 |

A page that changes often approaches ~5,400 bytes durable once its changelog
fills. Against ~21 KB/page today this is ~4.2× smaller: 100k pages goes from
~2.1 GB to ~500 MB. The two largest survivors are the FTS index and the
vectors, meaning disk is occupied by search structures rather than hoarded
pages. Binary quantization with an int8 rerank pass is the next lever if
another ~1.5 KB/page is wanted later, once int8 has been measured.

### Hardware

Distillation is the only part of this design whose cost is hardware-dependent.
Everything else — spool reaping, chunking, int8 quantization, the excerpt
cache, contentless FTS — costs roughly the same everywhere and pays for itself
in bytes. So the throughput question is narrow: how fast does the local model
generate?

Measured on the laptop (Ryzen AI 9 HX 370, 24 threads, Radeon 890M integrated
only — no NVIDIA, no ROCm, so Ollama is CPU-bound): 61 tok/s generation,
~1,100 tok/s prompt eval, 1.53 s for a 3.2 KB page. That is the pessimistic
bound and it is what produced the CPU-host regime above.

The intended indexing host is the workstation with an NVIDIA RTX 5070 Ti.
`qwen2:1.5b` is 934 MB against 16 GB of VRAM, so it resides entirely on the
card with room for a larger distill model later if wanted. Generation should
run several times faster than 61 tok/s, which puts distillation at or below
embedding cost and removes the throughput objection outright. Treating
distillation as a fixed tax is therefore wrong; it is a tax on machines
without a GPU.

This maps onto the cooperative vision rather than fighting it. The coop model
is friends sharing derived indexes over explicit peer lists, and derived-only
exports — the thing this design produces — are exactly what gets shared. If
one peer owns the GPU, that peer absorbs the distillation-heavy crawling and
everyone gets the abstracts. Concentrating expensive compute on whoever owns
the hardware is a feature of a cooperative, not a workaround for a slow
laptop; it is the same argument that makes sharing indexes worthwhile in the
first place.

The split already exists in this user's own setup: the workstation indexes,
the laptop queries and crawls. Crawling never touches Ollama (see Data flow),
so the laptop's role costs nothing in generation time. The design should
assume that indexing and querying may run on different machines against the
same corpus rather than assume one host does everything.

### Testing

The headline test is an executable statement of the invariant: crawl a
fixture page containing a rare multi-word sentinel phrase, index it, then
scan the data directory for the phrase. Two details keep it honest:

- The excerpt cache must be force-expired and swept first, since `gc` only
  reaps *expired* rows and a 30-day TTL leaves the sentinel genuinely on disk.
- The scan must decompress excerpt rows before matching, or zstd hides the
  bytes and the test passes for the wrong reason — staying green even if
  Tier 1 lost its TTL entirely.

FTS5 stores tokens and positions in binary blobs rather than contiguous text,
so a phrase scan passes honestly while individual terms remain indexed. If
this test fails, the design has been violated.

Around it:

- Unit: spool delete/GC ordering, shared-hash deletion safety, excerpt TTL
  sweep, per-dimension int8 round-trip error bounds, no-Ollama fallback
  abstract composition, changelog cap.
- Chunker: an edit in the middle of a document perturbs only local chunk
  boundaries — assert unchanged chunk hashes on either side of the edit.
- Change capture: a v1→v2 fixture asserting a one-paragraph edit produces a
  changelog entry and triggers exactly one re-embed. `wiremock` is already a
  dev-dependency, so embed calls are countable.
- Skip path: a page marked `abstract_source='fallback'` is re-distilled on
  the next index run despite an unchanged `content_hash`; two distinct URLs
  with identical content both get rows.
- Eval: recall@10 and MRR on the existing corpus, measured before and after
  re-chunking, int8 quantization, and contentless FTS — separately, so a
  regression is attributable.
- Footprint regression: index a fixture corpus, assert bytes-per-page stays
  under threshold.

### Rollout

Ordered by increasing irreversibility, and governed by one constraint:
**everything that must be re-derived from page text has to land before the
text is dropped.** Re-chunking and back-filling abstracts both read
`pages.content`; if the column goes first, they can only be done by
re-crawling the entire corpus.

1. `rhizome gc` + `VACUUM` + `auto_vacuum=incremental` — no schema change,
   reclaims 48 MB immediately
2. Spool drain-on-index, with grace period and shared-hash safety; skip-path
   corrections (`(url, content_hash)`, repair states)
3. Content-defined chunking; re-chunk and re-embed the existing corpus
4. int8 quantization with per-dimension scales, gated on eval
5. Excerpt cache with shared dictionary; drop `chunk_text`
6. Distillation + changelog; back-fill abstracts for the existing corpus
7. Contentless FTS; export path rework; drop `pages.content`;
   `rhizome backup`; `migrate --v5`

Steps 1–2 are worth having regardless of whether the rest is completed.

Steps 1–5 are unconditional wins: their cost is the same on any machine and
they are pure byte reductions. **Step 6 (distillation) is the only step whose
cost is hardware-dependent**, and it should be entered after measuring
generation throughput on the machine that will actually index — not on
whichever machine happens to be running the migration. If that measurement is
poor, the mitigations in Components (triage gating, `qwen2:0.5b`,
`distill_concurrency`) are the dials to turn before questioning the step.
Step 7 depends on step 6 only in the sense that abstracts should exist before
the text they were derived from is dropped.

## Configuration

New keys under `[index.retention]`:

| key | default | meaning |
|---|---|---|
| `spool_grace_hours` | 24 | keep indexed spool files this long |
| `excerpt_ttl_days` | 30 | excerpt cache lifetime |
| `excerpt_chars` | 300 | per-chunk excerpt size |
| `changelog_max_entries` | 10 | per-page changelog cap |
| `enable_distillation` | true | write LLM abstracts at index time |
| `distill_model` | `triage_model` | model for abstracts; `qwen2:0.5b` for speed |
| `distill_concurrency` | 4 | in-flight Ollama distill requests |
| `distill_informative_only` | true | LLM abstracts only for `Informative` pages |

## Revision notes

Revised 2026-08-15 following code review. Material changes: rollout reordered
so re-chunking and abstract back-fill precede dropping `pages.content`;
content-defined chunking added to scope (the incremental re-embed claim was
false against the fixed-stride chunker); backup separated from peer export
via `VACUUM INTO`, since a derived-only export cannot restore an FTS index;
int8 quantization changed from fixed [-1,1] to per-dimension scaling;
skip-path corrections added so repair states are reachable and distinct URLs
with identical content both index; spool deletion made safe for shared
content hashes; distillation moved outside the write transaction; shared zstd
dictionary specified for the excerpt cache; invariant test corrected to
force-expire and decompress; footprint and changelog figures reconciled.

Amended 2026-08-15 after measuring indexer throughput against live Ollama and
clarifying the target hardware:

- **Tier 0 spool bound restated as two regimes** rather than "minutes to
  hours." The bound is indexer throughput over crawler throughput, which is
  hardware-dependent. On a CPU-bound host the indexer is ~3.5× slower than the
  spider (~2.2 s/page vs 1.5 pages/s), so the backlog approximates the whole
  crawl: 100k pages peaks near ~600 MB of spool and drains over days. On a GPU
  host the indexer outruns the crawler and the original "minutes" claim holds.
  Both numbers are stated; the transient-vs-permanent argument is unaffected.
- **Distillation throughput mitigations designed in**, not deferred: gate LLM
  distillation on the `Informative` triage tier (`ollama.rs:313`) so
  Discussion/Data/Dross pages take the free meta-description-plus-headings
  composition; a configurable `distill_model` allowing `qwen2:0.5b`; and
  concurrent Ollama requests via `distill_concurrency`. Three new config keys.
  A third `abstract_source` value, `'triage_gated'`, distinguishes an intended
  non-LLM abstract from a degraded `'fallback'` one so the repair path does
  not fire on gated pages.
- **Hardware section added.** Measurements came from the laptop (Ryzen AI 9
  HX 370, integrated graphics only, so Ollama is CPU-bound); the intended
  indexing host is an RTX 5070 Ti, where `qwen2:1.5b` fits VRAM many times
  over and distillation should fall at or below embedding cost. The section
  connects this to the cooperative vision: the peer with the GPU absorbs
  distillation-heavy crawling and shares the result, and derived-only exports
  are precisely what gets shared, so concentrating heavy compute on whoever
  owns the hardware is a property of the coop model rather than a workaround.
  It also records the existing split — workstation indexes, laptop queries and
  crawls — as an assumption the design should support.
- **Rollout annotated:** steps 1–5 are unconditional wins; step 6
  (distillation) is the only hardware-dependent step and should be entered
  after measuring generation throughput on the machine that will index.

## Decomposition

Fourteen PR-scoped tasks, ordered by increasing irreversibility. The ordering
constraint from Rollout is binding: everything re-derived from page text must
land before the text is dropped. Full step-by-step detail lives in
`docs/superpowers/plans/2026-08-15-ephemeral-content-retention.md`.

Index-DB schema versions advance one per landing step, 5 through 11. The
user-facing `rhizome migrate --v5` flag and the export format's 3→5 bump are
unchanged from the Components section.

### T1: Retention config and `rhizome gc`

**Acceptance criteria**
- [ ] `[index.retention]` parses all eight keys with the documented defaults
- [ ] `IndexConfig::distill_model()` falls back to `triage_model` when unset
- [ ] `rhizome gc` sets `auto_vacuum=incremental` and runs `VACUUM` on both DBs
- [ ] `gc` reports bytes reclaimed per database and is a no-op on missing paths
- [ ] Running `gc` on the live install reclaims the `crawl.db` freelist

**Scope** `src/config.rs`, `src/gc.rs` (new), `src/lib.rs`, `src/main.rs`

**Depends on** none

**Out of scope** spool and excerpt sweeping (T3, T7 wire them into `run_gc`)

### T2: Skip-path corrections

**Acceptance criteria**
- [ ] `FtsIndex::is_indexed` keys on `(url, content_hash)`, not the hash alone
- [ ] Two distinct URLs serving byte-identical content each get their own row
- [ ] An `index_state = 'needs_repair'` row is not treated as indexed
- [ ] `urls_needing_repair()` lists degraded rows
- [ ] Schema version 5

**Scope** `src/indexer/fts.rs`, `src/indexer/engine.rs`, `src/indexer/mod.rs`

**Depends on** none

**Out of scope** `abstract_source` as a repair trigger — added in T8

### T3: Spool drain-on-index

**Acceptance criteria**
- [ ] `ContentStorage::delete`/`age`/`gc` exist; deleting an absent hash is not an error
- [ ] `gc` never removes a hash still referenced by a pending or in-flight frontier row
- [ ] `gc` respects `spool_grace_hours` and never reaps on a size threshold
- [ ] The indexer deletes a page's spool file only after its index write commits
- [ ] `--keep-spool` disables reaping; read-only engine users never reap

**Scope** `src/crawler/storage.rs`, `src/indexer/engine.rs`, `src/gc.rs`, `src/main.rs`

**Depends on** T1, T2

**Out of scope** keeping the spool file for degraded pages — added in T8

### T4: Content-defined chunking

**Acceptance criteria**
- [ ] Boundaries come from a Gear rolling hash with min/max size clamps
- [ ] A one-paragraph edit mid-document perturbs at most two chunks, with chunks unchanged on both sides
- [ ] Chunks are contiguous and ordered, with no overlap and no gaps
- [ ] Multi-byte text never splits a character
- [ ] The Gear table is deterministic across builds
- [ ] Pre-change eval baseline recorded

**Scope** `src/indexer/chunker.rs`, `src/indexer/engine.rs`, `eval/baseline.json`

**Depends on** none

**Out of scope** re-chunking the existing corpus — that is T5

### T5: Per-chunk hashes and incremental re-embed

**Acceptance criteria**
- [ ] `Chunk` and `IndexedChunk` carry a content-derived hash
- [ ] Unchanged chunks reuse their stored embedding instead of re-embedding
- [ ] A one-paragraph edit costs at most two embeddings
- [ ] `rhizome migrate --rechunk` re-chunks and re-embeds the corpus from `pages.content`
- [ ] The migration refuses to run once `pages.content` is gone
- [ ] Post-migration eval within 0.02 nDCG@10 of the T4 baseline
- [ ] Schema version 6

**Scope** `src/indexer/{chunker,vec_store,fts,engine,migrate,mod}.rs`, `src/main.rs`, `tests/incremental_reembed.rs`

**Depends on** T4

**Out of scope** changelog entries for changed pages — that is T10

### T6: int8 quantization with per-dimension scales

**Acceptance criteria**
- [ ] Scales are calibrated per dimension from a sampled corpus, not fixed to [-1, 1]
- [ ] Round-trip cosine similarity stays above 0.999 on normalized vectors
- [ ] Scales persist in `index_metadata` and are applied to query vectors too
- [ ] `vec_chunks` is declared `int8[768]`
- [ ] `rhizome migrate --int8` reports the scale uniformity ratio
- [ ] Eval gate: migration is reverted if recall regresses beyond the set margin
- [ ] Schema version 7

**Scope** `src/indexer/{quantize,vec_store,fts,migrate,ollama,mod}.rs`, `src/main.rs`

**Depends on** T5

**Out of scope** binary quantization with an int8 rerank pass — a later lever

### T7: Excerpt cache with a shared zstd dictionary

**Acceptance criteria**
- [ ] One bounded excerpt per chunk, truncated on a character boundary
- [ ] Compression uses a dictionary trained once and stored in `index_metadata`
- [ ] Dictionary compression beats standalone frames on a sample excerpt
- [ ] Expired rows read as absent and are removed by `sweep`
- [ ] `rhizome gc` sweeps expired excerpts
- [ ] `chunks.chunk_text` is dropped after back-fill
- [ ] Opening the cache without a trained dictionary fails loudly
- [ ] Schema version 8

**Scope** `Cargo.toml`, `src/indexer/{excerpt,vec_store,fts,engine,migrate,mod}.rs`, `src/gc.rs`, `src/main.rs`

**Depends on** T5, T6

**Out of scope** query-responsive excerpts — accepted loss, excerpts are chunk-leading

### T8: Distillation

**Acceptance criteria**
- [ ] LLM distillation runs only for `Informative` pages when `distill_informative_only`
- [ ] Non-informative pages record `abstract_source = 'triage_gated'` and are terminal
- [ ] Ollama failure records `'fallback'`, which makes the page eligible for repair
- [ ] The non-LLM fallback composes meta description plus headings, never page text
- [ ] `is_indexed` returns false for `'fallback'` rows; `'triage_gated'` rows are skipped normally
- [ ] Degraded pages keep their spool file
- [ ] `rhizome migrate --abstracts` back-fills from `pages.content` and warns if all pages degrade
- [ ] Distill throughput measured on the target indexing host
- [ ] Schema version 9

**Scope** `src/indexer/{distill,ollama,fts,engine,vec_store,migrate,mod}.rs`, `src/main.rs`

**Depends on** T2, T7

**Out of scope** concurrency across pages — that is T9

### T9: Concurrent index pipeline

**Acceptance criteria**
- [ ] `index_page` splits into an async `prepare_page` and a sync `commit_page`
- [ ] Preparation runs up to `distill_concurrency` pages at once; commits stay serial
- [ ] No Ollama call happens inside the write transaction
- [ ] Measured pages/s improves at concurrency 4 versus 1
- [ ] Indexing concurrently with a live crawl produces no `SQLITE_BUSY`

**Scope** `src/indexer/engine.rs`

**Depends on** T8

**Out of scope** spawning commits onto other tasks — the connection is not `Sync` by design

### T10: Page changelog

**Acceptance criteria**
- [ ] Entries record kind, simhash distance, and a delta note written from the previous abstract
- [ ] The cap keeps the N most recent entries plus the first, per page
- [ ] Notes are bounded to roughly 100 bytes
- [ ] A v1→v2 edit produces exactly one `changed` entry
- [ ] `rhizome list --verbose` renders a page's history
- [ ] Schema version 10

**Scope** `src/indexer/{changelog,fts,engine,mod}.rs`, `src/main.rs`, `tests/incremental_reembed.rs`

**Depends on** T8

**Out of scope** exposing changelog data through search ranking

### T11: `rhizome backup`

**Acceptance criteria**
- [ ] `VACUUM INTO` produces a copy whose FTS index is searchable without a rebuild
- [ ] Backup refuses to overwrite an existing file
- [ ] A `last_backup_at` marker is recorded in `index_metadata`
- [ ] Output states plainly that a peer export is not a backup

**Scope** `src/backup.rs` (new), `src/lib.rs`, `src/main.rs`

**Depends on** T6

**Out of scope** scheduled or automatic backups

### T12: Contentless FTS and dropping `pages.content`

**Acceptance criteria**
- [ ] `pages_fts` is `content=''` with `contentless_delete=1`; external-content triggers are gone
- [ ] `index_document` writes `pages_fts` directly and replaces stale rows on re-index
- [ ] `pages.content` is dropped; `rebuild_fts` is removed
- [ ] `get_stats` reports distinct indexed terms instead of a byte total
- [ ] Keyword search and BM25 ranking are unaffected
- [ ] `migrate --v5` refuses without a prior backup, and refuses when most abstracts are degraded
- [ ] Schema version 11

**Scope** `src/indexer/{fts,migrate,engine}.rs`, `src/main.rs`

**Depends on** T8, T10, T11

**Out of scope** FTS `snippet()` highlighting — accepted loss

### T13: Derived-only export

**Acceptance criteria**
- [ ] The export schema has no `content` column, no `chunk_text`, and no excerpts table
- [ ] The exported FTS index is written row-by-row, not rebuilt, and is searchable
- [ ] Exported vectors are `int8[768]`
- [ ] Abstracts travel; excerpts never do
- [ ] Export format version is 5 in both `schema_version` and `metadata`

**Scope** `src/indexer/export.rs`, `src/main.rs`

**Depends on** T12

**Out of scope** changing the import path's schema handling beyond confirming it accepts the format

### T14: Retention invariant and footprint regression tests

**Acceptance criteria**
- [ ] A sentinel phrase crawled and indexed is absent from every byte under the data dir after force-expiry and `gc`
- [ ] The scan decompresses excerpt rows before matching
- [ ] The page remains findable by a single term after its text is gone
- [ ] Bytes-per-page stays under the documented ceiling on a fixture corpus
- [ ] The tests assert `pages.content` and `chunks.chunk_text` have not returned

**Scope** `tests/retention_invariant.rs`, `tests/footprint_regression.rs`

**Depends on** T13

**Out of scope** corpus coverage work — the real daily-driver blocker, tracked separately
