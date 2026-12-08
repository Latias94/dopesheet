# Dopesheet Agent Guide

## Verification Commands

Run all gates before committing. For parallel worktrees, assign an isolated `--target-dir` per branch.

```sh
python scripts/check_core_dependencies.py
cargo fmt --all --check
cargo nextest run --workspace --all-features
cargo nextest run -p dopesheet-core --no-default-features --features eval
cargo test --workspace --doc --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy -p dopesheet-core --all-targets --no-default-features --features eval -- -D warnings
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features eval
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features edit
```

## Repository Invariants

- **Renderer-agnostic `no_std + alloc` core**: `dopesheet-core` enforces `#![no_std]`, `#![forbid(unsafe_code)]`, strictly synchronous `&self` / `&mut self` APIs (zero ambient clocks, zero threads, zero UI/GPU/math-framework/datetime/copyleft deps), and builds cleanly for `wasm32-unknown-unknown` under both `--no-default-features --features eval` and `--features edit`.
- **Canonical time & wide arithmetic**: Persist timestamps as `Tick(i64)` (default `705_600_000` Flicks/s); represent viewport/playback coordinates as limb-safe `TickReal` (`Q64.64`). Compute tick differences, segment ratios, and cycle remainders with wide `i128` / signed-`u128` arithmetic (never saturating subtraction for ratios, never absolute `f64` seconds prefixes in `TempoMap` or retiming).
- **Document-owned preview isolation**: `TimelineDoc` owns committed canonical state plus an optional pre-allocated `PreviewWorkspace` stamped with `(doc_id, owner_view, lease_seq, base_head)`. Every `Live` update mutates only `PreviewWorkspace`, projecting coincident gesture keys into a strictly increasing eval view (`t[i] < t[i+1]`). Any committed mutation invalidates active leases before publishing.
- **Branch-safe atomic history**: Every `EditDelta` validates `(doc_id, expected_head)` and pre-validates all ops/capacities before publishing a fresh monotonic `HistoryHeadId`. Undo/Redo stamps a new `HistoryHeadId` on the current head rather than reusing past epochs.
- **Explicit cache & cursor identity**: `EvalCursor` and `TimelineViewSnapshot` bind `(doc_id, track_id, track_rev, preview_seq)` and re-verify span bounds before reuse.
- **Exact validated persistence**: Deserialize through validated DTOs that check SoA lengths, strict sorting, finite floats, valid BPM/FrameRate domains, and rebuild `key_slots` and prefix caches.
- **Zero-allocation hot paths**: Pre-warmed `evaluate_curves_batch`, `sample_clips`, `sample_events_interval`, `Live` preview updates, and `build_view_snapshot` allocate `0 B` on the Rust heap; ImGui polyline rendering uses `DrawListMut::path_clear` / `path_line_to` / `path_stroke` (avoiding `add_polyline`'s per-point formatting).
- **Reference checkouts**: Treat `repo-ref/` strictly as read-only reference material outside the Cargo dependency graph.

## Architecture References

- System overview: `ARCHITECTURE.md`
- Architecture Decision Records:
  - `docs/adr/0001-integer-flicks-tickreal-and-segmented-tempomap.md`
  - `docs/adr/0002-soa-curves-monotonic-bezier-and-rotation-manifolds.md`
  - `docs/adr/0003-document-preview-workspace-history-and-multi-view-sessions.md`
  - `docs/adr/0004-transactional-nle-m4-envelopes-and-zero-alloc-projection.md`
