# Plan: #5 — Content-defined chunking

Issue: #5 · Epic: #1 · Spec: `docs/superpowers/specs/2026-08-15-ephemeral-content-retention-design.md` §T4
Source plan: `docs/superpowers/plans/2026-08-15-ephemeral-content-retention.md` Task 4

## Why

The chunker is a fixed-stride sliding window (`chunker.rs:38-77`), so chunk
edges are position-derived: editing one paragraph shifts every boundary after
it. That makes per-chunk hashing worthless, and the incremental re-embed in
#6 depends on it. Boundaries must come from the bytes themselves.

Overlap is dropped along with the stride. With overlap, an edit leaks into the
following chunk's prefix, which would break the acceptance criterion that
chunks are unchanged on *both* sides of an edit.

## Subsystem map (from scouts, recorded so a handoff need not re-derive it)

- `chunker.rs` is self-contained — no crate-internal imports, only `std`.
- Sole production consumer is `engine.rs`: constructs `Chunker::default()`
  at `:200`, calls `.chunk()` at `:490`, and reads only `.text` / `.index`
  from each `Chunk` at `:512-522`.
- **`start_char` / `end_char` are never read outside `chunker.rs`.** They are
  absent from `IndexedChunk` (`vec_store.rs:12-20`), from the `chunks` table
  (`vec_store.rs:50-60`), and from export/import/search. No migration needed.
- They are **already byte offsets** today despite the names — `chunk()` slices
  `text[start..end]` directly and `snap_to_char_boundary` exists to make that
  safe. The rewrite does not change their meaning.
- No config key feeds chunk sizing; `Chunker::default()` hardcodes it. So the
  `new()` signature change touches no config schema.
- `max_chunks_per_page` truncates the returned `Vec<Chunk>` after chunking —
  orthogonal to boundary logic, left alone.

## Steps

- [ ] **1. Replace `mod tests`** in `src/indexer/chunker.rs` with the suite
      from the source plan: empty text, short text, contiguity/order, size
      bounds, edit-locality, multi-byte safety, token estimate.
      `test_chunks_have_overlap` is deleted outright — its premise is the
      behavior being removed.
- [ ] **2. Run `cargo test --lib indexer::chunker` — expect FAIL** on
      `test_edit_perturbs_only_local_boundaries` and on the no-overlap
      assertion in `test_chunks_are_contiguous_and_ordered`.
- [ ] **3. Replace the implementation** above `mod tests`: Gear rolling hash
      with a compile-time `splitmix64` table, `BOUNDARY_MASK` at bits 32..42
      (~43-byte window), min/max clamps, char-boundary snapping, and
      whitespace-tail absorption to keep chunks gapless.
      `Chunker::new(min_bytes, max_bytes)`; `default()` → `(1024, 4096)`.
- [ ] **4. Run `cargo test --lib indexer::chunker` — expect PASS (7 tests).**
- [ ] **5. Confirm `engine.rs` still compiles.** Per the map it needs no edit:
      `default()` survives and `chunk()`'s signature is unchanged.
      `cargo build`.
- [ ] **6. Record the pre-change eval baseline.**
      `cargo run -- eval --save-baseline`, then commit `eval/baseline.json`.
      Re-chunking changes nothing until the corpus is re-chunked in #6, so
      this is the number #6 diffs against.
      Note: the committed baseline is **stale** — it holds pre-`6c601c0`
      numbers (nDCG@10 0.895 / P@10 0.44) that that commit lifted to
      ~0.945 / ~0.48. Expect an upward delta; that is the point.
- [ ] **7. `cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test`**, then commit.

## Acceptance criteria → evidence

| Criterion | How it is evidenced |
|---|---|
| Gear rolling hash with min/max clamps | implementation + `test_chunks_respect_size_bounds` |
| Edit perturbs ≤2 chunks, both sides unchanged | `test_edit_perturbs_only_local_boundaries` |
| Contiguous, ordered, no overlap/gaps | `test_chunks_are_contiguous_and_ordered` |
| Multi-byte never split | `test_multibyte_text_never_splits_a_char` |
| Gear table deterministic across builds | `const fn gear_table()` — evaluated at compile time from a fixed seed, no `rand`, no build-time entropy |
| Pre-change eval baseline recorded | committed `eval/baseline.json` + run output |

## Environment notes

- **Worktrees need a symlink.** `Cargo.toml` declares `hypha = { path = "../hypha" }`,
  which resolves to `~/src/hypha` from the repo root but to
  `.worktrees/hypha` from inside a worktree. Fixed locally with
  `ln -s ~/src/hypha .worktrees/hypha` (inside the gitignored dir).
- **Step 6 cannot run in CI.** `IndexEngine::new` hard-fails without a live
  Ollama (`engine.rs:152-170`) and needs a populated
  `~/.local/share/rhizome/index.db`. Both present on this machine.

## Out of scope

Re-chunking the existing corpus (#6, `rhizome migrate --rechunk`).
`estimate_tokens` is dead in production — only its own test calls it. Left
in place rather than widening scope; flagged on the PR.
