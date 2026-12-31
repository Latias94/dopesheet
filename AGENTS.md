# Dopesheet Agent Guide

## Verification Commands

Run `cargo fmt --all` after Rust edits and run all gates before committing. For parallel worktrees, assign an isolated `--target-dir` per branch. In PowerShell set `$env:RUSTDOCFLAGS = '-D warnings'` before invoking `cargo doc`.

```sh
python scripts/check_core_dependencies.py
cargo fmt --all -- --check
cargo nextest run --workspace --all-features
cargo nextest run -p dopesheet-core --no-default-features --features eval
cargo nextest run -p dopesheet-core --no-default-features --features eval,binary
cargo nextest run -p dopesheet-core --no-default-features --features edit
cargo nextest run -p dopesheet-core --no-default-features --features edit,binary
cargo nextest run -p dopesheet --no-default-features --features edit
cargo nextest run -p dopesheet --no-default-features --features gltf
cargo nextest run -p dopesheet --no-default-features --features otio
cargo nextest run -p dopesheet --no-default-features --features parallel
cargo nextest run -p dopesheet-wasm --no-default-features
cargo test --workspace --doc --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy -p dopesheet-core --all-targets --no-default-features --features eval -- -D warnings
cargo clippy -p dopesheet-core --all-targets --no-default-features --features eval,binary -- -D warnings
cargo clippy -p dopesheet-core --all-targets --no-default-features --features edit -- -D warnings
cargo clippy -p dopesheet-wasm --all-targets --no-default-features -- -D warnings
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features eval
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features eval,binary
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features edit,binary
cargo check -p dopesheet-core --target wasm32-unknown-unknown --no-default-features --features edit,nle,binary
cargo check -p dopesheet-wasm --target wasm32-unknown-unknown
cargo check -p dopesheet-wasm --target wasm32-unknown-unknown --no-default-features
cargo check -p dopesheet-bench --benches --all-features
```

For performance and archive changes, run the release allocation gates and all five ignored soaks. Count the `: benchmark` lines in Criterion's listing.

```sh
cargo test --release -p dopesheet-bench --lib incremental:: -- --nocapture --test-threads=1
cargo nextest run --release -p dopesheet-bench -p dopesheet-ffi --all-features --run-ignored only --test-threads 1
cargo bench -p dopesheet-bench --all-features -- --list
```

## Repository Invariants

- **Renderer-agnostic `no_std + alloc` core**: `dopesheet-core` enforces `#![no_std]`, `#![forbid(unsafe_code)]`, strictly synchronous `&self` / `&mut self` APIs (zero ambient clocks, zero threads, zero UI/GPU/math-framework/datetime/copyleft deps), separates optional NLE authoring/reflow behind the default-on `nle` feature while keeping `ClipTrack` and `.dsbin` v2 lossless across all profiles, and builds cleanly for `wasm32-unknown-unknown` under `--no-default-features --features eval`, `eval,binary`, `edit,binary`, and `edit,nle,binary`. Only `dopesheet-ffi` opts out of `forbid(unsafe_code)` with `unsafe_op_in_unsafe_fn = "deny"` and `clippy::undocumented_unsafe_blocks = "deny"`.
- **Canonical time & wide arithmetic**: Persist timestamps as `Tick(i64)` (default `705_600_000` Flicks/s); represent viewport/playback coordinates as limb-safe `TickReal` (`Q64.64`). Compute tick differences, segment ratios, and cycle remainders with wide `i128` / signed-`u128` arithmetic (never saturating subtraction for ratios, never absolute `f64` seconds prefixes in `TempoMap` or retiming).
- **Document-owned preview isolation**. Keep Live changes in `PreviewWorkspace`. Local leases reuse track mirrors and transform selected keys. Preserve every gesture identity and project strictly increasing eval times. Validate the publication and exact `PreviewStamp` before publishing a prepared gesture. Committed mutations invalidate active leases.
- **Atomic history, host-controlled commits, and pane updates**. Validate `DocumentStamp` and stage operations and capacity checks before publication. `handle_input` is uniformly controlled across session, workspace, host, and editor; `dispatch_input` routes through `CommitPolicy` (`Immediate` / `External`) and `HistoryPolicy` (`Internal` / `External`), returning opaque sparse `TimelineUndoRecord` values for host-owned Undo stacks that replay via `PublicationLog` without full projection rebuilds. Issue fresh heads on apply, Undo and Redo. Enforce both `HistoryLimits` budgets, decouple `ClockBinding` from `PaneLinkPolicy`, track monotonic `TransportRevisions` (separating explicit seeks from normal playback), and respect `EditCapabilities`.
- **Concurrent playback**. Share immutable `CompiledCurvePlan`, `CompiledQuatPlan` and `CompiledGroupPlan` across readers of one publication. Prepare exclusive `PlaybackScratch` per reader. Apply `EvalPolicy::playback()` consistently across plans, compiled batches, sharded batches, and C99 FFI.
- **Phase preservation**. Keep clip-local `FadeEnvelope` and overlap-local `TransitionEnvelope` domains independent. Preserve phase and rising clip identity through NLE edits unless `NleEditOptions` requests a different policy.
- **Explicit cache & cursor identity**: `EvalCursor`, `CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`, and `TimelineViewSnapshot` bind explicit `(InstanceId, doc_id, history_head, publish_rev)` / `(track_id, track_rev, preview_seq)` identity and re-verify span bounds before reuse.
- **Validated persistence**. Write tagged `.dsbin` v2, migrate v1, and use `encode_doc_v1_compatible` only for lossless downgrades. Reject unknown required sections and charge optional sections against work limits. Apply `DecodeLimits` to binary and bounded JSON inputs. Validate SoA lengths, strict ordering, finite values, BPM and frame rates, and sparse live-slot `max_generation` before rebuilding indices.
- **Allocation budgets and layered invalidation**. Gate 100k-key local Live updates at 0 B and single-key prepare, publish and history record below 64 KiB. Keep static snapshot primitives free of `selected`/`hovered` state so hover and selection (without `selected_only`) update only `InteractionSnapshot` at 0 B with zero `static_content` or `storage` bumps. Warmed `SubSequenceWorkspace` curve and event sampling, grouped row filtering, scroll windows, M4 `Envelope` spans, `PlaybackIntervals` / widget `show_into`, and incremental snapshot triggers must allocate 0 B. Keep `size_of::<VisibleCurveSegment>() == 48` (with 16-bit `SegmentEndpoints` + 8-bit `SegmentOriginFlags`), `size_of::<VisibleM4Span>() == 16`, and `size_of::<CurveWrite>() <= 40`.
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
