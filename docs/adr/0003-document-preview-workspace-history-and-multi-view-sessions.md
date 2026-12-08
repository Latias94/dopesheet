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
   - A `LeaseId` binds `(doc_id: DocId, owner: SessionId, lease_seq: u64, base_head: HistoryHeadId)`.
   - Readers explicitly select `ReadView::Committed`, `ReadView::Preview(LeaseId)`, or `ReadView::ActivePreview` (falling back to `Committed` when no lease is active).
   - Any committed mutation (including external host Undo or `apply_delta`) invalidates and discards any active `PreviewWorkspace` first (bumping `preview_seq` and `history_head`), so a delayed `Cancel` from a stale view is a safe no-op and can never overwrite committed host state.
2. **Gesture Key Buffer vs. Strictly Increasing Projected Eval View**:
   - Inside `PreviewWorkspace`, touched `CurveTrack`s retain two pre-allocated scratch representations:
     1. **Gesture Buffer**: preserves every original `KeyId` and its immutable `Begin` snapshot so box-scaling through `0.0` (and negative reflection swapping handles and interval ownership) never crushes or deletes keys, and hit-testing lists every key in a coincident stack.
     2. **Projected Eval Track**: collapses any equal-tick group deterministically by `(begin_order, key_id)` (deriving incoming `pre_value`, outgoing `value`, and exact knot value per `KeyCollisionPolicy`) into a **strictly increasing (`t[0] < t[1] < ...`)** track shared identically by 3D runtime eval, GraphEditor curves, DopeSheet, and M4 envelopes.
   - Empty tracks, single-key tracks, and all-collapsed tracks follow explicit segmentless evaluation rules (`default_value` or single-key hold).
   - Negative-scale reflection transforms keys from immutable `Begin` snapshots via integer `i128` offset rounding (`pivot + round((t_orig - pivot) * scale)` with exact identity shortcut for `scale == 1.0`), swaps `(in_handle, out_handle)` negating `dt`, remaps interval `Interpolation` ownership to the new left key, and re-canonicalizes dual-valued knots cleanly.
3. **Branch-Safe Atomic History (`DocId` + `HistoryHeadId` + `publish_rev`)**:
   - `TimelineDoc` maintains three distinct identity/version coordinates:
     - `doc_id: DocId(u64)`: unique logical document identity.
     - `history_head: HistoryHeadId(u64)`: unique per-document state identifier incremented strictly monotonically on **every** committed apply, Undo, or Redo (never reused after branching).
     - `publish_rev: u64` & `preview_seq: u64`: monotonic cache invalidation counters.
   - `EditDelta` carries `(doc_id, expected_head, forward_ops, inverse_ops, survivor_map)`. Applying validates `doc_id == self.doc_id && expected_head == self.history_head`, pre-validates all ops and target capacities before mutating a single field, and publishes a brand-new `HistoryHeadId`.
   - In **Controlled Mode** (`fret` / `nara`), `commit_lease` returns a `CommitProposal` without mutating committed state; the host validates and calls `doc.apply_delta` once (zero double-Undo, zero side-effect rollback leaks; host callbacks run strictly after `&mut TimelineDoc` borrow ends).
   - In **Uncontrolled Mode**, `HistoryStack` records `(forward_ops, inverse_ops)` and synthesizes a fresh `EditDelta` stamped against the current `history_head` on every `undo()` / `redo()`.
4. **Explicit Cache & Cursor Binding**:
   - `EvalCursor` stores `(doc_id, track_id, track_rev, preview_seq, seg_idx, CursorState)` and verifies `t` still sits inside `[times[seg_idx], times[seg_idx + 1])` before reusing `seg_idx`.
   - `TimelineSession` persists selection strictly by stable generational IDs (`KeyId`, `ClipId`, `TrackId`, `MarkerId`), applying `survivor_map` returned on `Commit` and lazily pruning dead generations. Focus loss (`WindowBlur`) and `Esc` trigger mandatory `cancel_if_active()`.

## Consequences & Trade-offs
- **Gains**: Zero split-brain ownership between editor previews and host Undo, bit-identical preview reads across all views and 3D runtime, lossless scale-through-zero gestures, and mathematically sound branched Undo/Redo.
- **Costs**: `PreviewWorkspace` allocates scratch buffers proportional to the *currently edited* tracks/items on first warmup (0 B steady-state thereafter).

## Considered Options
- **Mutating canonical `CurveTrack` in-place during `Live`**: Rejected because external host Undo + delayed `Cancel` silently overwrites committed state, and coincident `<=` keys corrupt binary search and C2 tangents.
- **Single monotonic `DocumentEpoch` counter**: Rejected because it cannot distinguish two documents at the same epoch or detect branched Undo/Redo history collisions.
