# ADR-0006 — Composition Schema, Curve Modifiers, Media Laps, Hermite Rotations, and Runtime Identity

- Status — Accepted
- Date — 2026-12-09

## Context and Decision Drivers

This ADR establishes the canonical editing and runtime composition schema shared across reference evaluation, compiled batches, and binary or interchange codecs. The core retains its synchronous `no_std + alloc` dependency boundary, exact timestamp arithmetic, atomic publication, and allocation-free warmed sampling and projection.

Logical archive identities and publication counters can coincide across separately loaded documents. A composition runtime must also support procedural curves, repeating media, component-wise quaternion splines, host-owned sequence references, and archive restoration of branched handle allocators.

## Decision Outcome

### Runtime instance identity

`InstanceId` is issued by a process-local monotonic `AtomicU64` starting at one. Every `TimelineDoc::new`, canonical restore, and clone receives a fresh instance ID. A clone copies committed canonical state and starts with an empty preview workspace. Instance identity is excluded from the archive.

`DocumentStamp` combines this instance with `DocId` and `HistoryHeadId`. Lease identity includes the instance even if owner, sequence and base head coincide. Deltas, plans, proposals, sessions and history reject a foreign instance. Intentional replay requires explicit `EditDelta::rebind_to_doc`. Archives preserve logical counters. Each load creates a fresh runtime instance.

`EvalCursor` binds the instance, logical document, publication head and revision, track ID and revision, and selected preview sequence. Span reuse additionally checks the mapped time against the cached span. `CompiledCurveBatch` validates the same document instance and committed publication before reading its prevalidated slot indices and descriptors. `SnapshotIdentity` includes the instance alongside its publication and read-view stamps.

### Sharing a compiled publication

`CompiledCurvePlan`, `CompiledQuatPlan` and `CompiledGroupPlan` hold immutable compilation results bound to a publication. Each concurrent reader prepares a separate `PlaybackScratch` from `plan.requirements()` and supplies its own output. Plan clones share a `PlanId`. Scratch checks plan identity before reusing mutable span state. A stale publication requires recompilation. Undersized scratch fails before output writes. The mutable batch APIs retain their own playback state.

`EvalPolicy` unifies mute inheritance, lock behavior, solo scope, inheritance and activation, and zero-weight event handling. `playback()` inherits mute and solo from ancestors, treats locks as edit constraints and activates request-scoped solo for eligible writers with nonzero gain. Zero-gain events trigger by default. `raw()` bypasses mute and solo filters for export. Compatibility batches use family-specific `legacy_v03_*` presets.

### Ordered scalar modifiers and analytic bounds

`CurveTrack` owns an ordered stack of validated `CurveModifier` values. The empty stack retains the original sampling and envelope paths. Modifier edits are canonical transaction operations and advance history, publication, and track revisions while invalidating preview leases. Reordering takes a permutation of the current stack indices.

- `Stepped` maps time to the floor-aligned lattice `offset + floor((t - offset) / step) * step`. Multiple steps compose in stack order with wide integer arithmetic. Results outside the representable timestamp domain saturate at its boundary.
- `Noise` adds seeded, one-dimensional SplitMix64 gradient noise with smoothstep interpolation. Octaves double the lattice frequency and halve the weight. An octave count from one through six and normalization by the sum of those weights bound the perturbation by `abs(strength)`. Phase offsets are measured in ticks.
- `Wave` uses a positive period in ticks and a phase measured in cycles. Sine and triangle reach their positive peak at a quarter cycle, and square is positive during the first half cycle. Additive and multiplicative modes apply `offset + amplitude * shape` to the base value.
- `Limits` clamps to its optional finite lower and upper bounds.

All ranges are half-open and tested against the original tick. Time modifiers run first, followed by sampling the mapped base curve, including its extrapolation. Value modifiers then run in stack order at the original time. Period and noise lattice reduction operate on the integer fixed-point numerator and the exact binary64 period significand and exponent before converting the local remainder to floating point. Finite saturation handles intermediate overflow.

The range query partitions the closed query window at every modifier range endpoint. Each resulting sub-interval has constant modifier membership. It maps both endpoints through the active time modifiers, queries the base envelope over the mapped interval, and applies analytic interval arithmetic in value-stack order. Noise widens both bounds by its absolute strength. Additive wave bounds use `offset ± abs(amplitude)`. Multiplicative wave bounds use all four products of the base and gain interval endpoints. Limits clamp both endpoints. The union covers the entire requested window, including extrapolated base spans and the exact outgoing side of each range boundary.

Committed and projected preview queries share this procedure and reuse their base envelope caches. Bounds include endpoint-anchored base samples to retain precision next to wide span endpoints. Graph normalization consumes these bounds. Modified graph curves are sampled at pixel-scale intervals and on both sides of each modifier range boundary, while authored knots and tangents remain editable controls. Oscillations below pixel resolution are represented by sampled geometry with conservative analytic normalization. Existing compiled batches use the reference modifier path for modified tracks and preserve their cached descriptors for unmodified tracks. `plan_bake_modifiers` publishes a range replacement of modified samples and clears the entire stack in one delta. Empty modified tracks require explicit bake bounds. Ordinary curve baking also consumes the stack when modifiers are present.

### Clip warp isolation and half-open media laps

`ClipTimeWarp::Curve` evaluates the raw scalar samples with held endpoints, independent of the curve's modifiers and extrapolation settings. Clip source-window and crossfade-handle validation use the same raw map. This keeps a warp's authored source geometry stable under modifier-only edits.

`ClipLoopMode` is `Clamp` by default and also supports `Loop` and `PingPong`. `fold_media_tick` uses a wide Euclidean quotient of the unfolded `Q64.64` coordinate relative to integer media bounds. Clamp accepts an ordered closed span and returns lap zero. Repeating modes require a positive span.

Loop laps own `[lo, hi)`. At `hi`, lap one begins at `lo`. Ping-pong laps with even indices own `[lo, hi)`, and odd laps own `(lo, hi]`. Each turnaround belongs to its outgoing lap, including negative laps. `FoldedMediaSample` exposes the folded tick, signed `i128` lap, and reversal flag. `ActiveClipSample` exposes the corresponding signed `i64` cycle index and reversed-cycle flag across looping source validation, clip sampling, and unfolded warped event traversal.

`plan_split` and `check_split` reject cuts in the half-open crossfade interval through `SplitInsideTransition`, including linked peers. Cutting at the start can reverse the fade through equal-start ID ordering. Cutting at the exclusive end preserves the whole transition.

### Native quaternion Hermite interpolation

`QuatInterp::CubicHermite` evaluates the raw four-component Hermite polynomial with the left key's outgoing and right key's incoming derivatives multiplied by the span duration in ticks. The result is normalized. Authored quaternion signs remain intact throughout the polynomial, matching glTF `CUBICSPLINE` semantics. Local distances to the nearer endpoint retain precision on wide spans. Derivative terms are combined before scaling by duration, and an overflowing polynomial is rescaled before normalization. A norm below `1e-12` uses the deterministic spherical interpolation fallback.

Clipboard operations preserve both authored quaternion derivatives, including incoming derivatives on mixed interpolation tracks. Time mirroring swaps and negates the derivatives.

`QuatTrack` materializes two derivative arrays when a Hermite key first appears. Their lengths match the timestamp, quaternion, interpolation, and dense-key arrays. Insert, update, move, and removal preserve this alignment. A track without Hermite keys or nonzero derivatives can release both derivative arrays, preserving zero heap storage for legacy interpolation tracks. New Hermite key transaction operations carry both finite four-component derivatives. A key can retain its derivatives while its outgoing interpolation changes even if no Hermite key remains.

### Canonical restore and generation high-water marks

`model::dto` and `TimelineDoc::try_from(TimelineDocDto)` are available in the eval profile. The optional `serde` feature adds serialization derives and the document's serde adapters. Binary codecs can construct these same DTOs and pass through the canonical validator. Restoration validates ordered SoA arrays, finite values, modifier domains, Hermite derivatives, hierarchy, IDs, and media windows, and rebuilds derived indices.

`ArenaDto::high_water` carries sparse `(slot_index, max_generation)` records for live slots restored to a historical generation below their allocation high-water mark. `CurveTrackDto`, `QuatTrackDto`, and `DiscreteTrackDto` carry the same records for key arenas. Vacant handles already encode the high-water generation and reuse order. Restore validates record indices, uniqueness, and generation monotonicity before applying them. Exhausted generations retire their vacant slots. This preserves handle uniqueness after Undo, archive reload, and a fresh branch allocation.

The v0.1 archive defaults are empty high-water, modifier, and tangent arrays and `ClipLoopMode::Clamp`. A frozen archive emitted by the v0.1 serializer verifies compatibility. Both serde-backed and serde-free restoration issue a fresh runtime instance identity.

### Typed composition contracts

`LayerOrderPolicy` defaults to `TrackTreePreorder` on new documents. `Explicit` requires a complete permutation of live tracks. `LegacySlotOrder` preserves historical archive order. `LayerStackDirection::TopDown` lets later layers override earlier ones, and `BottomUp` reverses traversal.

`SubSequenceRef` pairs a logical document scope with a host payload key. `SubSequenceResolver` lends child documents to the compiler. `LogicalSubSequenceBinding` selects an asset, a generational clip path or any instance, then maps a target binding, document-scoped track or legacy track to an output slot. The original `SubSequenceBinding` converts to `AnyInstance` plus `LegacyTrack`. Scoped selectors disambiguate equal track handles in distinct child documents.

`CompiledSubSequencePlan` resolves reachable instances in layer order, checks ancestor cycles and bounds compile work. `plan.workspace()` provisions a `SubSequenceWorkspace` for reachable depth, bound slots and traversal budgets. Warmed `evaluate_curves` and `sample_events` allocate 0 B. Event hits borrow workspace storage and retain the instance path. Consume them before reusing the workspace. ADR-0001 defines nested time projection.

`LayerCurveRequest` adds an optional scalar weight track to the existing fixed weight and blend settings. The existing `CurveEvalRequest` layout and calls remain source-compatible across reference and compiled composition evaluation.

### v0.7.0 Evolution: DAG `InstancePathId` Drill-In & Rational `ParentTimeMap`

- **Arbitrary-Depth DAG Drill-In Identity (`InstancePathId`)**: `InstancePathId::new(root_doc)` and `InstancePathId::try_child(clip_id)` represent generational clip paths from the root document through arbitrary DAG nesting depths (matching `CompiledSubSequencePlan`'s ancestor-only cycle guard and effective depth `min(budget.max_depth, 16)`), distinguishing multiple instances of the same child sequence document without conflating their loop laps or parent windows.
- **Honest Rational Inverse Time Mapping (`ParentTimeMap`)**: When editing inside a drilled-in sub-sequence (`SequenceWorkspace`), `map_child_to_parent_detailed` returns a structured enum `ParentTimeMap::{Unique(TickReal), NearestBranch(TickReal), Frozen { anchor: TickReal }, OutOfBounds(TickReal)}` using exact wide rational inverse scaling and turning-point branch selection for `PingPong` / `Linear` / `Curve`-warped parent clips, while an unmoved child playhead (`seek_rev` unchanged and no playback step) restores the exact `saved_parent_playhead: TickReal` on pop with zero drift.

## Consequences

- Separate runtime instances can share an archive identity and counters safely. Compiled spans are invalidated before reuse across instances.
- Modifier evaluation is deterministic and allocation-free. Range bounds conservatively enclose procedural values even where a sampling grid would miss extrema. Modifier range partitioning scans the stack for each boundary and reuses the existing envelope tree.
- Canonical media lap ownership and Hermite key storage give upcoming composition and interchange work a common schema. Mixed interpolation tracks allocate derivative arrays for Hermite keys and retained authored derivatives.
- Sparse high-water records preserve allocator history with empty arrays in ordinary unbranched documents. Retiring an exhausted slot trades reuse capacity for generation uniqueness.

## Considered Options

- Persist runtime identity with the archive. Rejected because loading one archive twice would reproduce the identity and allow stale cached spans to alias.
- Transform one base viewport bound by every modifier. Rejected because stepping can read outside the viewport and ranged modifiers change the active stack within it.
- Reuse closed-endpoint scalar extrapolation for media loops. Rejected because media events require a single outgoing lap to own each seam.
- Store quaternion derivatives as mandatory arrays or convert component Hermite to Squad. Rejected because legacy rotation tracks should retain their heap footprint and interchange needs the signed component-wise polynomial.
- Build independent binary and serde validators. Rejected because shared canonical restoration avoids divergence in handle and numeric invariants.
