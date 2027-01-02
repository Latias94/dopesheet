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

- **Renderer-agnostic `no_std + alloc` core & headless `studio` SSOT**: `dopesheet-core` enforces `#![no_std]`, `#![forbid(unsafe_code)]`, strictly synchronous `&self` / `&mut self` APIs (zero ambient clocks, zero threads, zero UI/GPU/math-framework/datetime/copyleft deps), separates optional NLE authoring/reflow behind the default-on `nle` feature while keeping `ClipTrack` and `.dsbin` v2 lossless across all profiles, and builds cleanly for `wasm32-unknown-unknown` under `--no-default-features --features eval`, `eval,binary`, `edit,binary`, and `edit,nle,binary`. `dopesheet::studio` enforces `#![forbid(unsafe_code)]` and compiles cleanly under `dopesheet --no-default-features --features edit` (`no_std + alloc`) as the single source of truth for studio controllers shared across `egui`, `imgui`, and `wasm`. Only `dopesheet-ffi` opts out of `forbid(unsafe_code)` with `unsafe_op_in_unsafe_fn = "deny"` and `clippy::undocumented_unsafe_blocks = "deny"`.
- **Canonical time & wide arithmetic**: Persist timestamps as `Tick(i64)` (default `705_600_000` Flicks/s); represent viewport/playback coordinates as limb-safe `TickReal` (`Q64.64`). Compute tick differences, segment ratios, and cycle remainders with wide `i128` / signed-`u128` arithmetic (never saturating subtraction for ratios, never absolute `f64` seconds prefixes in `TempoMap` or retiming).
- **Document-owned preview isolation**: Keep Live changes in `PreviewWorkspace` (including `CurveSculpt`, `TimeExtend`, `CompoundEditSession`, and NLE `Slip`/`Slide` `LiveReflow`). `GestureLifecycle` (`Idle | Active | Frozen`) makes `gesture == None && awaiting_commit == true` unrepresentable. Local leases reuse track mirrors and transform selected keys. Preserve every gesture identity and project strictly increasing eval times. Validate the publication and exact `PreviewStamp` before publishing a prepared gesture (keeping `CommitPolicy::External` clip/sculpt/time-extend/compound previews non-consuming until host approval or rollback), track live/frozen preview ownership via `PendingPreviewOwnership`, and clean up pane-owned transient/pending/compound state across `MultiViewHost::clear_transient_state`, `advance_view`, and `close_pane`. Committed mutations invalidate active leases.
- **Atomic history, host-controlled commits, multi-host `SequenceWorkspace`, and pane updates**: Validate `DocumentStamp` and stage operations and capacity checks before publication; `Staging` snapshots only `owned ∩ dirty` tracks into `Tracks::Entries` so read-only staging dependencies never bloat Undo records or roll back monotonic `TrackEntry.revision`. `handle_input` is uniformly controlled across session, workspace, host, and editor; `dispatch_input` routes through `CommitPolicy` (`Immediate` / `External`) and `HistoryPolicy` (`Internal` / `External`), returning opaque sparse `TimelineUndoRecord` values for host-owned Undo stacks that replay via `PublicationLog` without full projection rebuilds; `dopesheet::studio::FrameEditGate` prevents same-frame double-submit under `CommitPolicy::External`. Authoring planners cover `AutoKeyMode` / `plan_auto_key`, `RetimePivotMode::Custom(Tick)`, and `plan_set_compound_values_masked(dirty_mask)`. `SequenceWorkspace` gives each registered `DocId` its own complete `MultiViewHost`, preserving independent history, pending transactions, and clocks across sub-sequence drill-in under all four `CommitPolicy × HistoryPolicy` combinations, with exact `InstancePathId` DAG paths and zero-drift unmoved-playhead pop. Issue fresh heads on apply, Undo and Redo. Enforce both `HistoryLimits` budgets, decouple `ClockBinding` from `PaneLinkPolicy`, track monotonic `TransportRevisions` (separating explicit seeks from normal playback), and respect `EditCapabilities`.
- **Concurrent playback**: Share immutable `CompiledCurvePlan`, `CompiledQuatPlan` and `CompiledGroupPlan` across readers of one publication. Prepare exclusive `PlaybackScratch` per reader. Apply `EvalPolicy::playback()` consistently across plans, compiled batches, sharded batches, and C99 FFI.
- **Phase preservation & live warp validation**: Keep clip-local `FadeEnvelope` and overlap-local `TransitionEnvelope` domains independent. Preserve phase and rising clip identity through NLE edits unless `NleEditOptions` requests a different policy. Validate post-tangent-solve candidate warp curves during `CurveDrag` against `validate_clip_source_bounds` and `validate_crossfade_pair`.
- **Explicit cache & cursor identity**: `EvalCursor`, `CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`, and `TimelineViewSnapshot` bind explicit `(InstanceId, doc_id, history_head, publish_rev)` / `(track_id, track_rev, preview_seq)` identity and re-verify span bounds before reuse.
- **Validated persistence (`.dsbin` v2 Tags `1..=7`)**: Write tagged `.dsbin` v2 (including required singleton Tags `5 = KEY_TYPES`, `6 = TANGENT_FLAGS`, `7 = DISCRETE_META`), migrate v1 and legacy v2/JSON (`Aligned | Free -> WEIGHTED`) losslessly, and use `encode_doc_v1_compatible` strictly for lossless downgrades (rejecting non-default key types, non-legacy tangent flags, non-opaque discrete kinds, and payload metadata). Reject unknown required sections and charge optional sections against work limits. Apply `DecodeLimits` to binary and bounded JSON inputs. Validate SoA lengths, strict ordering, finite values, BPM and frame rates, and sparse live-slot `max_generation` before rebuilding indices.
- **Allocation budgets, layout invariants, and layered invalidation**: Gate 100k-key local Live updates, `CurveSculpt` (`LocalAuto` `PushPull`) live updates, `TimeExtend` multi-track live updates, and `WorkRangeEdge`/`WorkRangeBody` live drags at `0 B`, and single-key / sculpt prepare, publish and history record below `64 KiB`. Keep static snapshot primitives free of `selected`/`hovered` state so hover, `Razor` hover preview, and selection (without `selected_only`) update only `InteractionSnapshot` at `0 B` with zero `static_content` or `storage` bumps. Enforce `StickyRowLayout` as the Paint/Hit/Marquee SSOT (`pinned_rows`, `pinned_rows_height_px`), Dual Ruler (`secondary_ruler_mode`, `effective_ruler_height_px()`), and `GraphSpatialIndex` (`32×16` flat CSR screen-tile grid + `CurveEnvelopeTree` Y-cull, bit-for-bit parity with `hit_test_brute_force`) at `0 B` steady state. Gate `GhostCurveBank` overlay toggles (`Overlay`-only), `CurveIsolationMode::Off <-> DimUnpinned` (`Styles`-only, zero curve re-tessellation), `TrackChangeMask::KEY_METADATA` in-place `KeyframeType` patches (zero `CurveEnvelopeTree` invalidation or curve re-tessellation), `ColorRgba` strip + single-channel drag projection, `DiscreteTrack` state bands + `SnapshotTextPool` sticky labels, `QuatTrack` Graph Editor (`ComponentsXyzw` / `AngularVelocityDeg` + `±q` badges), `Slip`/`Slide` `LiveReflow` preview, and `sample_motion_path_2d` buffer reuse at `0 B`, alongside warmed `SubSequenceWorkspace`, grouped row filtering, scroll windows, M4 `Envelope` spans, `PlaybackIntervals` / widget `show_into`, and incremental snapshot triggers. Maintain static POD layout contracts: `size_of::<KeyTangent>() == 40`, `size_of::<VisibleGraphKey>() == 48`, `size_of::<VisibleKeyMarker>() == 40`, `size_of::<VisibleTangentHandle>() == 36`, `size_of::<VisibleCurveSegment>() == 48` (with 16-bit `SegmentEndpoints` + 8-bit `SegmentOriginFlags`), `size_of::<VisibleM4Span>() == 16`, `size_of::<CachedSpan>() == 64`, and `size_of::<CurveWrite>() <= 40`.
- **Zero-allocation hot paths**: Pre-warmed `evaluate_curves_batch`, `CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`, `ShardedCurveBatch` / `ShardedQuatBatch` (on a warmed pool), `sample_clips`, `sample_events_interval`, `sample_motion_path_2d`, `Live` preview updates, and `build_view_snapshot` allocate `0 B` on the Rust heap; ImGui polyline rendering uses `DrawListMut::path_clear` / `path_line_to` / `path_stroke`.
- **Reference checkouts**: Treat `repo-ref/` strictly as read-only reference material outside the Cargo dependency graph.

## Architecture References

- System overview: `ARCHITECTURE.md`
- Host integration playbook: `docs/HOST_INTEGRATION.md`
- Architecture Decision Records:
  - `docs/adr/0001-integer-flicks-tickreal-and-segmented-tempomap.md`
  - `docs/adr/0002-soa-curves-monotonic-bezier-and-rotation-manifolds.md`
  - `docs/adr/0003-document-preview-workspace-history-and-multi-view-sessions.md`
  - `docs/adr/0004-transactional-nle-m4-envelopes-and-zero-alloc-projection.md`
  - `docs/adr/0005-curve-processing-and-authoring-ops.md`
  - `docs/adr/0006-composition-modifiers-loops-hermite-and-instance-identity.md`
  - `docs/adr/0007-dsbin-compact-binary-format.md`
  - `docs/adr/0008-c99-ffi-and-wasm-abi-boundaries.md`
  - `docs/adr/0009-headless-studio-controllers-and-cross-frontend-parity.md`
