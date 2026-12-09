# ADR-0006 — Composition Schema, Curve Modifiers, Media Laps, Hermite Rotations, and Runtime Identity

- Status — Accepted
- Date — 2026-12-09

## Context and Decision Drivers

Wave B0 establishes the v0.2 canonical editing and runtime schema. Reference composition evaluation (B1), compiled composition batches (B2), and binary or interchange codecs (C) share these types. The core retains its synchronous `no_std + alloc` dependency boundary, exact timestamp arithmetic, atomic publication, and allocation-free warmed sampling and projection.

Logical archive identities and publication counters can coincide across separately loaded documents. A composition runtime must also support procedural curves, repeating media, component-wise quaternion splines, host-owned sequence references, and archive restoration of branched handle allocators.

## Decision Outcome

### Runtime instance identity

`InstanceId` is issued by a process-local monotonic `AtomicU64` starting at one. Every `TimelineDoc::new`, canonical restore, and clone receives a fresh instance ID. A clone copies committed canonical state and starts with an empty preview workspace. Instance identity is excluded from the archive.

`EvalCursor` binds the instance, logical document, publication head and revision, track ID and revision, and selected preview sequence. Span reuse additionally checks the mapped time against the cached span. `CompiledCurveBatch` validates the same document instance and committed publication before reading its prevalidated slot indices and descriptors. `SnapshotIdentity` includes the instance alongside its publication and read-view stamps.

### Ordered scalar modifiers and analytic bounds (T1-A)

`CurveTrack` owns an ordered stack of validated `CurveModifier` values. The empty stack retains the original sampling and envelope paths. Modifier edits are canonical transaction operations and advance history, publication, and track revisions while invalidating preview leases. Reordering takes a permutation of the current stack indices.

- `Stepped` maps time to the floor-aligned lattice `offset + floor((t - offset) / step) * step`. Multiple steps compose in stack order with wide integer arithmetic. Results outside the representable timestamp domain saturate at its boundary.
- `Noise` adds seeded, one-dimensional SplitMix64 gradient noise with smoothstep interpolation. Octaves double the lattice frequency and halve the weight. An octave count from one through six and normalization by the sum of those weights bound the perturbation by `abs(strength)`. Phase offsets are measured in ticks.
- `Wave` uses a positive period in ticks and a phase measured in cycles. Sine and triangle reach their positive peak at a quarter cycle, and square is positive during the first half cycle. Additive and multiplicative modes apply `offset + amplitude * shape` to the base value.
- `Limits` clamps to its optional finite lower and upper bounds.

All ranges are half-open and tested against the original tick. Time modifiers run first, followed by sampling the mapped base curve, including its extrapolation. Value modifiers then run in stack order at the original time. Period and noise lattice reduction operate on the integer fixed-point numerator and the exact binary64 period significand and exponent before converting the local remainder to floating point. Finite saturation handles intermediate overflow.

The T1-A range query partitions the closed query window at every modifier range endpoint. Each resulting sub-interval has constant modifier membership. It maps both endpoints through the active time modifiers, queries the base envelope over the mapped interval, and applies analytic interval arithmetic in value-stack order. Noise widens both bounds by its absolute strength. Additive wave bounds use `offset ± abs(amplitude)`. Multiplicative wave bounds use all four products of the base and gain interval endpoints. Limits clamp both endpoints. The union covers the entire requested window, including extrapolated base spans and the exact outgoing side of each range boundary.

Committed and projected preview queries share this procedure and reuse their base envelope caches. Bounds include endpoint-anchored base samples to retain precision next to wide span endpoints. Graph normalization consumes these bounds. Modified graph curves are sampled at pixel-scale intervals and on both sides of each modifier range boundary, while authored knots and tangents remain editable controls. Oscillations below pixel resolution are represented by sampled geometry with conservative analytic normalization. Existing compiled batches use the reference modifier path for modified tracks and preserve their cached descriptors for unmodified tracks. `plan_bake_modifiers` publishes a range replacement of modified samples and clears the entire stack in one delta. Empty modified tracks require explicit bake bounds. Ordinary curve baking also consumes the stack when modifiers are present.

### Clip warp isolation and half-open media laps

`ClipTimeWarp::Curve` evaluates the raw scalar samples with held endpoints, independent of the curve's modifiers and extrapolation settings. Clip source-window and crossfade-handle validation use the same raw map. This keeps a warp's authored source geometry stable under modifier-only edits.

`ClipLoopMode` is `Clamp` by default and also supports `Loop` and `PingPong`. `fold_media_tick` uses a wide Euclidean quotient of the unfolded `Q64.64` coordinate relative to integer media bounds. Clamp accepts an ordered closed span and returns lap zero. Repeating modes require a positive span.

Loop laps own `[lo, hi)`. At `hi`, lap one begins at `lo`. Ping-pong laps with even indices own `[lo, hi)`, and odd laps own `(lo, hi]`. Each turnaround belongs to its outgoing lap, including negative laps. `FoldedMediaSample` exposes the folded tick, signed `i128` lap, and reversal flag. The `ActiveClipSample` schema exposes a signed `i64` cycle index and reversed-cycle flag. B0 initializes these fields to zero and false. B1 owns the integration of looping source validation, clip sampling, and warped event traversal.

`plan_split` and `check_split` block a cut strictly inside a crossfade's overlap through `SplitInsideTransition`, including linked peers affected by the split. Splits at overlap boundaries can preserve the entire transition and its progress curve.

### Native quaternion Hermite interpolation (T3-A)

`QuatInterp::CubicHermite` evaluates the raw four-component Hermite polynomial with the left key's outgoing and right key's incoming derivatives multiplied by the span duration in ticks. The result is normalized. Authored quaternion signs remain intact throughout the polynomial, matching glTF `CUBICSPLINE` semantics. Local distances to the nearer endpoint retain precision on wide spans. Derivative terms are combined before scaling by duration, and an overflowing polynomial is rescaled before normalization. A norm below `1e-12` uses the deterministic spherical interpolation fallback.

`QuatTrack` materializes two derivative arrays when a Hermite key first appears. Their lengths match the timestamp, quaternion, interpolation, and dense-key arrays. Insert, update, move, and removal preserve this alignment. A track without Hermite keys releases both derivative arrays, preserving zero heap storage for legacy interpolation tracks. New Hermite key transaction operations carry both finite four-component derivatives. A key can retain its derivatives while its outgoing interpolation changes, provided another Hermite key still uses the arrays.

### Canonical restore and generation high-water marks (T2-A)

`model::dto` and `TimelineDoc::try_from(TimelineDocDto)` are available in the eval profile. The optional `serde` feature adds serialization derives and the document's serde adapters. Binary codecs can construct these same DTOs and pass through the canonical validator. Restoration validates ordered SoA arrays, finite values, modifier domains, Hermite derivatives, hierarchy, IDs, and media windows, and rebuilds derived indices.

`ArenaDto::high_water` carries sparse `(slot_index, max_generation)` records for live slots restored to a historical generation below their allocation high-water mark. `CurveTrackDto`, `QuatTrackDto`, and `DiscreteTrackDto` carry the same records for key arenas. Vacant handles already encode the high-water generation and reuse order. Restore validates record indices, uniqueness, and generation monotonicity before applying them. Exhausted generations retire their vacant slots. This preserves handle uniqueness after Undo, archive reload, and a fresh branch allocation.

The v0.1 archive defaults are empty high-water, modifier, and tangent arrays and `ClipLoopMode::Clamp`. A frozen archive emitted by the v0.1 serializer verifies compatibility. Both serde-backed and serde-free restoration issue a fresh runtime instance identity.

### Typed composition contracts

`SubSequenceRef` pairs a logical document scope with a host payload key. `SubSequenceResolver` borrows the resolved child document from the host. `SubSequenceBinding` maps a child track to an output slot, and `SubSequenceConfig` defaults the recursion limit to eight. These schema types carry no renderer or host resource ownership.

`LayerCurveRequest` adds an optional scalar weight track to the existing fixed weight and blend settings. The existing `CurveEvalRequest` layout and calls remain source-compatible. B1 and B2 implement reference and compiled composition evaluation using these types.

## Consequences

- Separate runtime instances can share an archive identity and counters safely. Compiled spans are invalidated before reuse across instances.
- Modifier evaluation is deterministic and allocation-free. Range bounds conservatively enclose procedural values even where a sampling grid would miss extrema. Modifier range partitioning scans the stack for each boundary and reuses the existing envelope tree.
- Canonical media lap ownership and Hermite key storage give upcoming composition and interchange work a common schema. Mixed interpolation tracks allocate derivative arrays only while a Hermite key exists.
- Sparse high-water records preserve allocator history with empty arrays in ordinary unbranched documents. Retiring an exhausted slot trades reuse capacity for generation uniqueness.

## Considered Options

- Persist runtime identity with the archive. Rejected because loading one archive twice would reproduce the identity and allow stale cached spans to alias.
- Transform one base viewport bound by every modifier. Rejected because stepping can read outside the viewport and ranged modifiers change the active stack within it.
- Reuse closed-endpoint scalar extrapolation for media loops. Rejected because media events require a single outgoing lap to own each seam.
- Store quaternion derivatives as mandatory arrays or convert component Hermite to Squad. Rejected because legacy rotation tracks should retain their heap footprint and interchange needs the signed component-wise polynomial.
- Build independent binary and serde validators. Rejected because shared canonical restoration avoids divergence in handle and numeric invariants.
