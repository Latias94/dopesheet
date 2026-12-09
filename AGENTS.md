# Dopesheet Agent Guide

## Verification Commands

Run all gates before committing. For parallel worktrees, assign an isolated `--target-dir` per branch.

```sh
python scripts/check_core_dependencies.py
cargo fmt --all --check
cargo nextest run --workspace --all-features
cargo nextest run -p dopesheet-core --no-default-features --features eval
cargo nextest run -p dopesheet-core --no-default-features --features eval,binary
cargo nextest run -p dopesheet --no-default-features --features gltf
cargo nextest run -p dopesheet --no-default-features --features otio
cargo nextest run -p dopesheet --no-default-features --features parallel
cargo test --workspace --doc --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy -p dopesheet-core --all-targets --no-default-features --features eval -- -D warnings
cargo clippy -p dopesheet-core --all-targets --no-default-features --features eval,binary -- -D warnings
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features eval
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features eval,binary
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features edit,binary
cargo check -p dopesheet-wasm --target wasm32-unknown-unknown
cargo check -p dopesheet-bench --benches --all-features
```

## Repository Invariants

- **Renderer-agnostic `no_std + alloc` core**: `dopesheet-core` enforces `#![no_std]`, `#![forbid(unsafe_code)]`, strictly synchronous `&self` / `&mut self` APIs (zero ambient clocks, zero threads, zero UI/GPU/math-framework/datetime/copyleft deps), and builds cleanly for `wasm32-unknown-unknown` under `--no-default-features --features eval`, `eval,binary`, and `edit,binary`. Only `dopesheet-ffi` opts out of `forbid(unsafe_code)` with `unsafe_op_in_unsafe_fn = "deny"` and `clippy::undocumented_unsafe_blocks = "deny"`.
- **Canonical time & wide arithmetic**: Persist timestamps as `Tick(i64)` (default `705_600_000` Flicks/s); represent viewport/playback coordinates as limb-safe `TickReal` (`Q64.64`). Compute tick differences, segment ratios, and cycle remainders with wide `i128` / signed-`u128` arithmetic (never saturating subtraction for ratios, never absolute `f64` seconds prefixes in `TempoMap` or retiming).
- **Document-owned preview isolation**: `TimelineDoc` owns committed canonical state plus an optional pre-allocated `PreviewWorkspace` stamped with `(doc_id, owner_view, lease_seq, base_head)`. Every `Live` update mutates only `PreviewWorkspace`, projecting coincident gesture keys into a strictly increasing eval view (`t[i] < t[i+1]`). Any committed mutation invalidates active leases before publishing.
- **Branch-safe atomic history**: Every `EditDelta` validates `(doc_id, expected_head)` and pre-validates all ops/capacities before publishing a fresh monotonic `HistoryHeadId`. Undo/Redo stamps a new `HistoryHeadId` on the current head rather than reusing past epochs.
- **Explicit cache & cursor identity**: `EvalCursor`, `CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`, and `TimelineViewSnapshot` bind explicit `(InstanceId, doc_id, history_head, publish_rev)` / `(track_id, track_rev, preview_seq)` identity and re-verify span bounds before reuse.
- **Exact validated persistence**: Deserialize JSON DTOs and `.dsbin` v1 archives through validated decoders enforcing SoA lengths, strict sorting, finite floats, valid BPM/FrameRate domains, sparse live-slot `max_generation` high-water marks, and `DecodeLimits` peak-memory / validation-work budgets before rebuilding derived indices.
- **Zero-allocation hot paths**: Pre-warmed `evaluate_curves_batch`, `CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`, `ShardedCurveBatch` / `ShardedQuatBatch` (on a warmed pool), `sample_clips`, `sample_events_interval`, `Live` preview updates, and `build_view_snapshot` allocate `0 B` on the Rust heap; ImGui polyline rendering uses `DrawListMut::path_clear` / `path_line_to` / `path_stroke`.
- **Reference checkouts**: Treat `repo-ref/` strictly as read-only reference material outside the Cargo dependency graph.

## Architecture References

- System overview: `ARCHITECTURE.md`
- Architecture Decision Records:
  - `docs/adr/0001-integer-flicks-tickreal-and-segmented-tempomap.md`
  - `docs/adr/0002-soa-curves-monotonic-bezier-and-rotation-manifolds.md`
  - `docs/adr/0003-document-preview-workspace-history-and-multi-view-sessions.md`
  - `docs/adr/0004-transactional-nle-m4-envelopes-and-zero-alloc-projection.md`
  - `docs/adr/0005-curve-processing-and-authoring-ops.md`
  - `docs/adr/0006-composition-modifiers-loops-hermite-and-instance-identity.md`
  - `docs/adr/0007-dsbin-compact-binary-format.md`
  - `docs/adr/0008-c99-ffi-and-wasm-abi-boundaries.md`
