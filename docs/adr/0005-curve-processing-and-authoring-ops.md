# ADR-0005: Offline Curve Processing and Atomic Authoring Operations

- **Status**: Accepted
- **Date**: 2026-12-09

## Context & Decision Drivers

- Baking playback and reducing noisy capture data need the same time, interpolation, and discontinuity semantics as runtime evaluation.
- A subrange edit needs to retain adjacent authored geometry and stable identities for selection, Undo, and Redo.
- An automatic tangent change can propagate across a continuous acceleration chain that extends beyond the selected values.

## Decision Outcome

`EditOutcome<T>` distinguishes an unchanged request from a publishable edit or plan. Empty operations still validate the document stamp. Only `Changed(AppliedDelta)` enters history. Field planners check the track and its ancestors before editing. `plan_replace_curve_keys` preserves IDs at matching ticks and makes repeated presets idempotent.

Use `estimate_bake_samples` to preview the output size and `BakeOptions::max_output_keys` to bound generation. `ModifierBakePolicy` makes the handling of modifiers on partial ranges explicit.


1. **Indexed Bake and Resample**
   - `BakeOptions` selects inclusive tick bounds or the extent of the resolved read view. Explicit bounds on an empty curve sample its `default_value`. The generated curve includes both endpoints and uses linear interpolation between samples.
   - Frame indices use the document tick rate and exact rational frame conversion. Musical indices project through the document `TempoMap` from beat zero. Fixed steps use the interval start and checked wide tick arithmetic. Each sample is rounded independently and coincident ticks are coalesced.
   - A bake plan keeps committed keys outside the interval and retains existing IDs at exact tick matches when requested. Exact boundary matches also retain the handles facing out of the interval.
2. **Sample-Bounded Cubic Simplification**
   - Constant spans, dual-valued knots, and pinned keys partition the input. The discontinuity policy can also retain the original spans approaching and departing each jump.
   - `StandardThird` solves a two-variable least-squares system for the vertical offsets. `FreeWeighted` evaluates monotone time handles through the existing Bezier time inverter, including valid controls beyond the span. New spans store manual handles and pass the runtime evaluator's error check at the original sample ticks with both sides of jumps retained.
   - An iterative work stack splits failed fits at their largest error. Repeated splits in the outer tenth switch to the midpoint, bounding the fitting work by `O(n log n)`. Exhausted split budgets retain original spans, so the tolerance continues to hold at key times.
3. **Time-Aware Smoothing and Cleanup**
   - Gaussian weights depend on tick distances. Moving averages integrate piecewise-linear samples over the window to account for irregular spacing. Dual-valued knots retain both values, and constant spans bound filter windows.
   - Value edits keep every key ID. The tangent solver updates the affected automatic acceleration chains through their manual or discontinuous boundaries and updates the dependent one-sided handles. A cyclic seam participates when the track's cyclic tangent conditions hold.
   - Cleanup protects endpoints and dual-valued knots and preserves the location and values of constant jumps. Linear merges use the removed knot's deviation. Curved merges evaluate the final span and bound the deviation over the full interval using Bezier controls or subdivided value bounds. Successive merges carry forward their error against the original curve.
4. **Branch-Bound Authoring Transactions**
   - Processing runs synchronously in the `edit` profile. Reads resolve through the document's view policy. Planners use the committed track for key identity and stamp a changed result against the current document and history head.
   - One `ReplaceCurveRange` operation publishes a processing result. Retained keys carry their IDs and new keys receive IDs on apply. The history stack captures one exact inverse for the operation. `EditOutcome::NoChange` leaves the head, Redo branch, and active preview lease intact.
   - Interactive authoring uses the document-owned preview workspace from ADR-0003. A controlled gesture can describe surviving and newly inserted keys in a `CommitProposal`. Selection consumers use track-qualified survivor mappings for collisions. Processing keeps explicit IDs for surviving keys and lets removed IDs expire.

## Consequences & Trade-offs

- Processing can allocate temporary sample, fit, and tangent buffers in the edit profile. Runtime evaluation retains its existing feature and allocation contracts.
- Cubic simplification bounds deviation at the input key times. Cleanup uses a whole-interval proof and may keep a key when its candidate exceeds the tolerance or the proof budget.
- Smoothing can publish tangent changes beyond the selected value bounds within an affected chain. Undo restores the entire result as one operation.

## Considered Options

- **Equal frame deltas** accumulate frame rounding errors when a frame occupies a fractional number of ticks.
- **Post-fit automatic tangents** change the measured span after error verification.
- **Sampling alone for redundant-key cleanup** can miss a narrow overshoot between probes.
- **Independent edits per key** expose intermediate curve states and split a single processing action across history entries.
