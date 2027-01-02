# ADR-0002: SoA F-Curves, Monotonic Cubic Bezier Solver, Dual-Valued Knots, and Rotation Manifolds

- **Status**: Accepted
- **Date**: 2026-12-09

## Context & Decision Drivers
- Animators require simultaneous support for Blender/Maya/Spine-grade 2D cubic Bezier F-Curves (weighted handles, overshoot arcs between equal-valued keys, `AutoClamped` zero-overshoot tangents, smooth $C^2$ acceleration chains, and zero-deflection De Casteljau breakdown insertion) alongside `O(1)` amortized zero-alloc game-runtime evaluation.
- Independent 4-channel `(x, y, z, w)` Bezier curves leave the $S^3$ quaternion hypersphere and cause 360° antipodal flips; cyclic loops cannot always be assigned globally consistent hemisphere signs.
- Storing handle `dt` as `f32` Flicks quantizes 1–10 s handles by 64–512 flicks, while `i64` handle `dt` truncates fractional De Casteljau split points (`1/3` tick).

## Decision Outcome
1. **Pure Scalar SoA `CurveTrack` + Stable Indirect `KeyId`s**:
   - Canonical `CurveTrack` stores parallel dense arrays: `times: Vec<Tick>` (strictly increasing in committed state), `values: Vec<f64>`, `tangents: Vec<KeyTangent>`, `dense_to_key: Vec<KeyId>`, plus generational `key_slots` providing `O(1)` stable `KeyId -> dense_idx` resolution.
   - `KeyTangent` stores **key-relative finite `f64` tick offsets** (`in_dt <= 0.0`, `out_dt >= 0.0`) and `f64` value offsets (`in_dv`, `out_dv`), keeping exact integer Flicks precision up to `2^53` ticks (147.7 days per single handle) while preserving lossless fractional De Casteljau subdivision handles (`insert_breakdown`) and eliminating `i64::MIN` negation overflow.
   - `Interpolation` (`Constant | Linear | CubicBezier | Easing(EasingSpec)`) and `TangentMode` (`AutoClamped | Auto | Vector | Aligned | Free`) are orthogonal fields so switching `CubicBezier -> Linear -> CubicBezier` preserves tangent mode and handle geometry.
2. **Dual-Valued Discontinuous Knots (`pre_values`)**:
   - Optional left-limit values live in a sparse side-vector `pre_values: Vec<(KeyId, f64)>` (`0 B` overhead when unused) supporting OpenUSD `TsSpline` discontinuous step knots.
   - All span consumers (flat-span fast path, tangent solver, M4 envelope, `insert_breakdown`, evaluation) read uniform endpoints: `left_out_value(i) = values[i]`, `right_in_value(i+1) = pre_value(i+1).unwrap_or(values[i+1])`, with right-continuous exact-knot evaluation (`eval(t_i) == values[i]`). Smoothing breaks cleanly at discontinuous knots.
3. **Monotonicity Clamping & RTSAFE Cubic Solver**:
   - `correct_bezpart_span` clamps each handle independently to segment span (`0 <= out_dt <= ΔT`, `0 <= -in_dt <= ΔT`), scaling `(dt, dv)` isotropically to preserve exact tangent slope while permitting full S-curves (`a + b > 1`).
   - Span evaluation (`eval_span_at_real(TickReal)`) runs exact endpoint checks first, then flat-span fast path (`left_out == right_in && out_dv == 0 && in_dv == 0`), then uniform-`1/3` Hermite fast path (verified in `f64` against clamped handles, never integer division), and finally **RTSAFE bracketed Newton-Bisection** on normalized `s ∈ [0, 1]` forcing bisection on `|x'(u)| < 1e-14`, out-of-bracket steps, or insufficient contraction, terminating strictly on bracket width `(hi - lo) <= 1e-12` (bounded `<= 54` iterations, immune to `(1, 1)` triple-root amplification).
4. **Honest Tangent Continuity Contracts**:
   - `TangentMode::AutoClamped` (default) guarantees local $C^1$ continuity with zero overshoot on extrema and monotonic spans.
   - `CurveSmoothMode::ContinuousAccel` solves the global tridiagonal Thomas system (periodic Sherman-Morrison when `cyclic_handles == true` and `len >= 3`, explicit short-track fallback for `< 3`). Any `AutoClamped` extrema lock or discontinuous knot acts as a **clamped boundary condition splitting the curve into independent $C^2$ sub-chains**, guaranteeing true $C^2$ smoothness within smooth chains without non-local Gibbs ringing across flat steps.
5. **Dual Rotation Representation (`ChannelGroup::Euler` + Co-Keyed `QuatTrack`)**:
   - Artist-authored multi-turn rotations (`0° -> 1440°`) use `ChannelGroup::Euler { tracks: [TrackId; 3], order: EulerOrder, unit: AngleUnit }` over three scalar `CurveTrack`s plus an explicit `euler_unroll_filter()` edit operator.
   - Baked mocap / glTF / game runtime rotations use a dedicated co-keyed SoA `QuatTrack` (`times: Vec<Tick>`, `quats: Vec<[f64; 4]>`, `interp: Constant | Slerp | Squad`, zero `glam` lock-in). Quaternions are validated finite/non-zero and unit-normalized on write; shortest-path hemisphere sign (`dot >= 0`) is chosen **per evaluated edge** (handling non-orientable closed loops like `0°/120°/240°`), and `Squad` computes inner tangents weighted by actual non-uniform tick intervals.
6. **Multi-Target `BindingSlotId` & Validated Persistence**:
   - Tracks bind via opaque `TargetBinding { slot: BindingSlotId, channel: ChannelPathId }` (Blender 4.4 / UE Sequencer pattern).
   - `serde` deserialization passes through validated DTOs verifying SoA array length parity, strict timestamp monotonicity, finite floats, valid handles, and rebuilding `key_slots` and envelope caches.

### v0.7.0 Evolution: Sparse `KeyframeType`, Weighted/Non-Weighted `TangentFlags`, and `QuatTrack` Graph Semantics

- **Sparse `KeyframeType` Side-Table**: `KeyframeType::{Keyframe, Breakdown, Extreme, Jitter, MovingHold}` (`#[repr(u8)]`) is stored in a sparse sorted side-vector `key_types: Vec<(KeyId, KeyframeType)>` (omitting default `Keyframe`) on `CurveTrack`, `QuatTrack`, and `DiscreteTrack` with `key_type` / `set_key_type` accessors in the `eval` profile. Keeping semantic key classification outside `CurveKey` (`72 B`) and `PreviewKey` (`160 B`) preserves zero overhead on untyped keys and avoids bloating 100k-key preview buffers. Metadata-only edits commit via `EditOp::SetKeyTypes` with `TrackChangeMask::KEY_METADATA`, skipping `CurveEnvelopeTree` invalidation while preserving `CompiledCurvePlan` publication identity.
- **Weighted vs. Non-Weighted Tangents (`TangentFlags`) & Unified Monotone Solver**: `#[repr(transparent)] pub struct TangentFlags(u8)` (`WEIGHTED = 1 << 0`, `MIRRORED_WEIGHT = 1 << 1`) packs into `KeyTangent`'s existing 4-byte tail padding (`const _: () = assert!(size_of::<KeyTangent>() == 40)`). Dual-handle monotonicity validation is unified across `ContinuousAccel` (`curve/tangent.rs`), Bezier evaluation (`curve/bezier.rs`), and M4 envelopes. Solver fixed-side masks are tracked independently of user `TangentMode::Free` so non-weighted `dt = ±span/3` re-normalization touches only eligible sides and preserves pinned boundary handles bit-for-bit (guarding `dt == 0.0` singularities and finite overflow). Handle ops add `plan_break_tangents`, `plan_unify_tangents`, `plan_flatten_tangents`, and `plan_set_tangent_weighted`.
- **Mathematically Exact `plan_euler_filter`**: Defaults to lossless per-axis `±360°` / `±2π` unwrap across standalone angle tracks and staggered `ChannelGroup::Euler` tracks (`value` and `pre_value` shifted by exact integer turns with zero pose distortion), with optional coupled 3-axis alternate-branch flips (`EulerFilterOptions::allow_branch_flip`) applied strictly at aligned ticks across all 6 `EulerOrder`s where `|cos(mid_rad)| > 1e-8` and both incoming and outgoing poses verify quaternion-equivalent.
- **`QuatTrack` Graph Series & Honest `CubicHermite` Hemisphere Semantics**: `QuatGraphMode::{ComponentsXyzw, AngularVelocityDeg, AngularVelocityRad}` projects quaternion tracks into `GraphSeriesKind::{QuatComponent(0..=3), QuatAngularVelocity}` (`VisibleCurveSegment` stays `48 B`), using analytic normalized quaternion derivatives for `CubicHermite` and exact relative quaternion angle `2 * atan2(||v||, |w|) / dt_sec` for `Slerp`/`Squad`. Display sign-lifting is strictly visual: `QuatDiscontinuityKind` distinguishes lossless `DoubleCoverAutoAligned` (`Slerp`/`Squad`) from trajectory-altering `DoubleCoverHermiteFlip` (`CubicHermite`), never silently flipping keys adjacent to `CubicHermite` segments; explicit Undo-able `plan_align_quat_hemispheres` performs the fixup when requested.

## Consequences & Trade-offs
- **Gains**: Unifies Blender, Spine 4.x, glTF Hermite, and OpenUSD `TsSpline` semantics in one cache-friendly SoA kernel without `glam` orphan-rule lock-in or numerical singularities.
- **Costs**: `KeyTangent` uses 8-byte `f64` for `in_dt`/`out_dt` rather than `f32`, prioritizing exactness and lossless De Casteljau splits over 8 bytes/key.

## Considered Options
- **Theatre.js normalized `[0..1]` handles**: Rejected due to divide-by-zero on equal-value adjacent keys and inability to maintain $C^1$ alignment across unequal spans.
- **Global sign-fixing pass on `QuatTrack`**: Rejected because closed loops (`0°/120°/240°`) admit no globally non-negative sign assignment; per-edge sign selection is universally sound.
