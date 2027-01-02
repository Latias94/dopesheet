# ADR-0003: Document-Owned `PreviewWorkspace`, Branch-Safe History, and Multi-View Sessions

- **Status**: Accepted
- **Date**: 2026-12-09

## Context & Decision Drivers
- Multiple views (`DopeSheet`, `GraphEditor`, `Inspector`, 3D engine preview) must inspect and edit one shared `TimelineDoc` concurrently with independent viewports, playheads, selections, and fold overrides while sharing one Undo history.
- Mutating committed document memory directly during `Live` drags risks clobbering concurrent host Undo edits on `Cancel`, violates Rust borrow rules across multi-view reads, and exposes zero-length duplicate-tick spans during box-scaling through `0.0`.
- Validating transactions solely on a monotonic integer `epoch` permits cross-document replays and stale inverse applications across branched Undo/Redo histories.

## Decision Outcome
1. **Strict Committed State vs. Document-Owned `PreviewWorkspace`**:
   - `TimelineDoc` owns committed canonical tracks/clips/markers plus an optional pre-allocated `PreviewWorkspace` (`Option<ActivePreview>`).
   - All lease operations (`begin_lease`, `update_lease`, `commit_lease`, `cancel_lease`) take short-lived `&mut TimelineDoc` borrows per call (never held across frames).
   - A `LeaseId` binds `(instance_id: InstanceId, doc_id: DocId, owner: SessionId, lease_seq: u64, base_head: HistoryHeadId)`.
   - Readers explicitly select `ReadView::Committed`, `ReadView::Preview(LeaseId)`, or `ReadView::ActivePreview` (falling back to `Committed` when no lease is active).
   - A committed mutation invalidates the active lease before publication. A delayed cancel cannot roll back a host edit. The workspace can reuse the underlying storage.
   - `begin_local_lease` / `begin_multi_key_lease` / `begin_marker_lease` / `begin_clip_preview_lease` validate selected generational IDs, budget mirrors for the affected tracks under `PreviewLimits`, and record dense Begin order. `update_local_lease` / `update_multi_key_lease` / `update_marker_lease` / `update_clip_preview_lease` visit selected items only, stage all tracks (including `validate_crossfade_pair` for clip reflow) before exposing changes, and report per-track damage. `ReadView`-aware runtime evaluators (`evaluate_quat_at_view`, `sample_clips_view`, `sample_events_interval_view`) read live Curve, Quat, Discrete, Marker, and Clip previews consistently with committed evaluation. `LocalEditIntent` controls tangent recalculation and collision handling.
2. **Gesture Key Buffer vs. Strictly Increasing Projected Eval View**:
   - Inside `PreviewWorkspace`, touched `CurveTrack`, `QuatTrack`, and `DiscreteTrack` mirrors retain two pre-allocated scratch representations:
     1. **Gesture Buffer**: preserves every original `KeyId` and its immutable `Begin` snapshot so box-scaling through `0.0` (and negative reflection swapping handles and interval ownership) never crushes or deletes keys, and hit-testing lists every key in a coincident stack.
     2. **Projected Eval Track**: collapses any equal-tick group deterministically by `(begin_order, key_id)` (deriving incoming `pre_value`, outgoing `value`, and exact knot value per `KeyCollisionPolicy`) into a **strictly increasing (`t[0] < t[1] < ...`)** track shared identically by 3D runtime eval, GraphEditor curves, DopeSheet, and M4 envelopes.
   - Empty tracks, single-key tracks, and all-collapsed tracks follow explicit segmentless evaluation rules (`default_value` or single-key hold).
   - Negative-scale reflection transforms keys from immutable `Begin` snapshots via integer `i128` offset rounding (`pivot + round((t_orig - pivot) * scale)` with exact identity shortcut for `scale == 1.0`), swaps `(in_handle, out_handle)` negating `dt`, scales scalar `in_dt`/`out_dt` by `|scale|` and Quat `CubicHermite` per-tick derivatives symmetrically by `1 / |scale|` (negating and swapping on negative scale), remaps interval `Interpolation` ownership to the new left key, and re-canonicalizes dual-valued knots cleanly.
3. **Branch-Safe Atomic History (`DocumentStamp` + `publish_rev`)**:
   - `TimelineDoc` maintains the following runtime coordinates:
     - `instance_id: InstanceId` identifies this live instance across clone and reload.
     - `doc_id: DocId(u64)`: unique logical document identity.
     - `history_head: HistoryHeadId(u64)`: unique per-document state identifier incremented strictly monotonically on **every** committed apply, Undo, or Redo (never reused after branching).
     - `publish_rev: u64` & `preview_seq: u64`: monotonic cache invalidation counters.
   - `DocumentStamp` combines instance, logical document and history head. Deltas, proposals, plans, restore edits, session bindings and history validate this identity. Deferred history jumps carry the stamp observed by the caller and validate it before synchronization or replay. A stale empty delta fails validation. A current empty delta without a restore patch returns `EditOutcome::NoChange`.
   - `TimelineEditor::handle_input` produces controlled proposals and plans. `apply_input_outcome` accepts them once. `dispatch_input` combines both steps. Only published edits enter history, and Undo and Redo issue fresh heads.
4. **Explicit Cache & Cursor Binding**:
   - `EvalCursor` checks instance, publication, track identity and revision, preview sequence and cached span bounds before reusing a segment.
   - `EditPolicy::ReadOnly` cancels the local mutation while allowing selection, framing, transport and peer previews. `InputChanges` reports actual changes across synchronization and dispatch (including `zoom_changed` via `Viewport2D::zoom_changed_from` and `scroll_changed`). Visibility covers filtering and collapse independently of scrolling. Preview changes compare the active lease and its sequence, so a publication without a preview leaves that flag clear. `CaptureEffect` reports net capture transitions (preserving cross-pane cancellation releases via `take_pending_capture_release()` until delivered), `CommitSummary` summarizes committed edits/Undo/Redo in `0 B` on non-commit frames, and `PendingAction` keeps controlled commit proposals, NLE plans, and history commands mutually exclusive. `SessionPreferences`, `OutlinerCommand`, `PaneQuery`, and `HistoryStack::entries_iter` eliminate host-side diffing and snapshot cloning. Use `cancel_gesture` for explicit cancellation.
5. **Pane ownership and publication order**
   - `MultiViewHost` owns panes keyed by `SessionId`. `TimelineEditor` borrows a workspace or one pane. Advance shared playback once and process each traversal and seek in order.
   - After publishing, cancel interrupted gestures before applying `SelectionRemap` (propagating restored marquee selections to linked peers even on unoriginated publications). Replay `replaced_keys` for every pane in publication order, including Redo and forward jumps. Only the origin consumes `initiating_view` for surviving duplicate or paste sources, including new destinations. Skipped writes preserve their sources. Prune stale handles after the last mapping.
   - Adoption invalidates incoming previews. `reload_doc` preserves pane IDs, preferences (resolving SMPTE drop-frame compatibility for the new timebase via `RulerMode::resolve_for_timebase`), and reusable snapshot storage, clears gestures and selections, resets history and pauses transport. Call `reconcile_external_doc_edit` after direct document writes.

### Preparing a gesture and recording history

`prepare_lease` builds a `PreparedEdit` against the current `PublicationStamp` and `PreviewStamp { lease, preview_seq }`. `publish_prepared` checks both again. Even a later Live update under the same lease makes the prepared gesture stale. Record the resulting `AppliedDelta` once after successful publication. A genuine `NoChange` preserves Redo.

Internal `RestoreBatch` variants retain sparse point changes, settings, splices and hierarchy moves for reversible edits. `HistoryStack::record_coalesced` merges consecutive edits sharing one `CoalesceKey` into a single O(1)-memory undo step (retaining the earliest restore state per target and breaking coalescing via `break_coalescing()` or structural barriers). `HistoryLimits` bounds the combined Undo and Redo chain by entry count and estimated retained bytes. The defaults are 100 entries and 64 MiB. `KeepNewest` permits a single oversized edit and exposes `over_budget()`. `DropAndReset` discards the chain when that edit cannot fit.

### Catching up a pane

The facade's `PublicationLog` retains ordered before/after stamps and `ChangeSet` values for 64 publications by default. A pane at the head is current. A contiguous suffix supplies incremental changes. A gap, eviction or discontinuity requires a full rebuild. This log serves projection independently of Undo retention.

`PaneLinkPolicy` links time window, playhead, selection, collapse, filter, graph Y and preview following independently. `EditCapabilities` gates selection, transport, keys, tangents, clips, markers, hierarchy, track properties, history and clipboard operations at the interaction boundary.

### v0.6.0 Evolution: Host-Controlled Commits, External Undo, and Decoupled Clocks

- `handle_input` is uniformly controlled across `TimelineSession`, `MultiViewHost`, `DopesheetWorkspace`, and `TimelineEditor`; `dispatch_input` routes through orthogonal `CommitPolicy` (`Immediate`, `External`) and `HistoryPolicy` (`Internal`, `External`) policies.
- All persistent write sources (pointer-release `PreparedEdit`, NLE `EditPlan`, breakdown commits, frozen clipboard pastes with unique `proposal_id`, shortcuts, outliner commands, and field edits) flow through a single `PendingTransaction` gate (`pending_transaction` / `accept_pending` / `reject_pending` or synchronous `dispatch_input_with_gate`), preserving the `<64 KiB` sparse 100k-key commit budget and validating `LeaseId` on reject so peer leases are never clobbered. Immediate receipt-only publications under `HistoryPolicy::External` enqueue inverses into a lossless FIFO queue drained via `drain_undo_records` / `take_undo_record`.
- Under `HistoryPolicy::External`, accepted publications return an opaque, move-only `TimelineUndoRecord` (`try_replay` / `check_replay` / `coalesce`) that hosts embed into a unified engine Undo stack and replay via `MultiViewHost::replay_undo` / `try_replay_undo`, broadcasting `ApplyReceipt`s incrementally through `PublicationLog` with full `SelectionRemap` and zero full-snapshot rebuilds.
- `ClockBinding` (`Shared`, `Independent`, `Group(ClockGroupId)`, `External`) decouples playback clock ownership from `PaneLinkPolicy`, while encapsulated `PlaybackController` maintains monotonic `TransportRevisions` (`seek`, `state`, `loop_range`, `reset`) and `SeekCause` so normal `step_playback` / `step_playback_into` never bumps `seek` revisions.

### v0.7.0 Evolution: External Clip/Sculpt Freeze, Multi-Host `SequenceWorkspace`, `CompoundEditSession`, Ghosts & Curve Isolation

- **Non-Consuming External Preview Freeze**: NLE drag releases (`Move`, `Trim`, `Roll`, `Slip`, `Slide`, `Ripple`) route through non-consuming `Payload::Plan` bound to `gesture_token` and exact `PreviewStamp`, and `CurveSculpt` (`BreakdownSelection`, `BlendToNeighbor`, `PushPull`, `BlendToDefault`) prepares via `prepare_curve_sculpt_commit` (`Payload::Prepared`) without consuming the lease early. Under `CommitPolicy::External`, live previews stay frozen across linked observers until host approval or rollback (`Escape` / `reject_pending`), keeping `LocalAuto` live sculpt updates at `0 B` and single-key commits `< 64 KiB`.
- **Multi-Host `SequenceWorkspace` (`crates/dopesheet/src/workspace/subsequence.rs`)**: Each registered `DocId` owns its own complete `MultiViewHost` inside `slots: BTreeMap<DocId, SequenceSlot>`. Drilling into or popping out of nested sub-sequences switches active slots without touching `HistoryStack`, `PublicationLog`, `PendingTransaction`, multi-pane clocks, or `InstanceId` — working cleanly across all four `CommitPolicy × HistoryPolicy` combinations and implementing `SubSequenceResolver` via zero-clone borrows. Each `SubSequenceFrame` records generational `InstancePathId`, `pinned_lap`, `reversed_cycle`, `saved_parent_playhead`, and `saved_child_seek_rev` so unmoved child pops restore the exact `TickReal` with zero drift while moved playheads project back via `ParentTimeMap`.
- **Single-Undo `CompoundEditSession`**: Multi-channel Inspector controls (`ColorRgba`, `Vec2`/`Vec3`/`Vec4`, `Euler`) drive `Begin -> Live Update -> Non-Consuming prepare_commit -> Single Commit / Cancel` against a shared `PreviewWorkspace` lease, producing one Undo record per drag under both `Immediate` and `External` policies.
- **Session `GhostCurveBank` & Pane-Local Curve Isolation**: Ephemeral ghost curves (capped at 64 tracks / 200k keys) project in the `Overlay` pass with `SegmentOriginFlags::GHOST_REFERENCE` (matching live `TrackNormalizationRange` in `Normalized` mode) without bumping `static_content` or `storage`, paired with one-way Undo-able `plan_restore_ghost_curve`. Pane-local `TimelineSession::pinned_curves` + `CurveIsolationMode::{Off, SoloPinned, DimUnpinned}` feed one unified visibility cache (disjoint from document-level `TrackFlags::RULER_PINNED`), with `DimUnpinned` emitting a `0 B` `ProjectionDamage::Styles` update without curve re-tessellation.

## Consequences & Trade-offs
- **Gains**: Zero split-brain ownership between editor previews and host Undo, bit-identical preview reads across all views and 3D runtime, lossless scale-through-zero gestures, and mathematically sound branched Undo/Redo.
- **Costs**: `PreviewWorkspace` allocates scratch buffers proportional to the *currently edited* tracks/items on first warmup (0 B steady-state thereafter).

## Considered Options
- **Mutating canonical `CurveTrack` in-place during `Live`**: Rejected because external host Undo + delayed `Cancel` silently overwrites committed state, and coincident `<=` keys corrupt binary search and C2 tangents.
- **Single monotonic `DocumentEpoch` counter**: Rejected because it cannot distinguish two documents at the same epoch or detect branched Undo/Redo history collisions.
