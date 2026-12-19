# ADR-0001: Integer Flicks, Limb-Safe `TickReal`, Segmented `TempoMap`, and Adaptive Ruler

- **Status**: Accepted
- **Date**: 2026-12-09

## Context & Decision Drivers
- Storing keyframe and clip timestamps as `f32`/`f64` seconds introduces binary-search epsilon drift, frame-boundary jitter, and duplicate-key stacking on long timelines.
- Audio, video, broadcast NTSC (`24000/1001`, `30000/1001`, `60000/1001`), high-refresh displays (`120/144/165/240 Hz`), and musical `Bars:Beats` with variable tempo ramps must coexist on one monotonic clock without cumulative drift or `f64` precision loss.
- Deep viewport zoom (sub-tick pan/zoom across multi-hour timelines) requires fractional coordinates without overflowing `i64`/`i128` differences or introducing external `typenum`/`fixed` compile bloat.

## Decision Outcome
1. **Canonical Integer Time (`Tick(i64)` & `TickRange`)**:
   - Canonical persisted timestamps use `Tick(pub i64)` with default `FLICKS_PER_SECOND = 705_600_000` (`2^9 * 3^2 * 5^5 * 7^2`), exactly dividing cinema/display rates (`24/25/30/48/50/60/90/100/120/144/240 Hz`), PCM audio (`44.1k/48k/96k/192k Hz`), and NTSC fractional frames (`29_429_400`, `23_543_520`, `11_771_760` ticks/frame) across ±414 years.
   - `TickRange { start: Tick, duration: Tick }` enforces `duration >= 0` and validates `start.checked_add(duration)` via `TickRange::try_new` (half-open `[start, start + duration)` semantics).
   - `FrameRate { num: u32, den: u32 }` enforces `num > 0 && den > 0`. Rational conversions compute from absolute origin via checked `i128` (`round_div_i128(frame * tps * den, num)`), preventing cumulative drift on non-Flick-divisible rates (`165 Hz`, `384 kHz`, `48 kHz` pulldown).
2. **Limb-Safe Fixed-Point Viewport & Sub-Tick Coordinates (`TickReal(i128)`)**:
   - `TickReal` represents signed `Q64.64` fixed-point ticks with explicit limb-decomposed multiplication and explicit rounding/overflow contracts.
   - Differences, segment normalization ratios, and Euclidean cycle remainders use wide signed-`u128` / `i128` magnitudes rather than saturating subtraction (preventing `i64::MIN..i64::MAX` midpoint saturation bugs). `PingPong` extrapolation uses Euclidean quotient parity (`q & 1`) rather than doubling period.
3. **Full Segmented Variable `TempoMap` & `TimeSigMap`**:
   - `TempoPoint { beat: f64, bpm: f64, curve: TempoCurve::{Constant, LinearRamp} }` enforces finite, strictly increasing `beat` and finite `bpm` in the validated domain `[0.01, 100_000.0]` BPM, extrapolating constantly before the first point and after the last point so BPM never crosses zero.
   - For `LinearRamp` from `(b0, bpm0)` to `(b1, bpm1)` with `k = (bpm1 - bpm0) / (b1 - b0)` and `r = k * db / bpm0`:
     - Forward time uses a 4-term Taylor series for `|r| < 1e-6`, `libm::log1p(r)` for `|r| < 0.25`, and scaled `libm::log(bpm_b / bpm0)` otherwise (guaranteeing finite non-`Inf` results across the entire validated BPM domain).
     - Inverse beat uses a 4-term Taylor series for `|x| < 1e-6` and scaled `libm::expm1` / `exp` with bounded argument verification on segment compilation.
   - Prefix sums store `start_tick: TickReal` accumulated directly from local segment durations as the **single authoritative time index** (never an absolute `f64` seconds lookup); intra-segment conversions subtract `start_tick` first so local deltas stay exact.
   - `TimeSigMap` anchors changes by strictly increasing `bar: i64` (deriving exact rational quarter-note `start_beat` from bar `0` with Euclidean division for negative bars) and supports optional beat-grouping descriptors (`[3, 3]` for `6/8`, `[2, 2, 3]` for `7/8`).
   - Musical snapping maps the surrounding grid beats through the local tempo segments into `TickReal` for comparison.
4. **Adaptive Multi-Scale `RulerSolver` (`edit` feature)**:
   - Implements Rerun-style 3-tier smooth fade (`Small`, `Medium`, `Big` with continuous `line_strength` and `label_alpha`) over integer grid-index enumeration (never `f64` `beat += 1` loops that stall at `2^53`).
   - Supports `Seconds`, `Frames`, `Smpte` (validating drop-frame strictly on legal rates `29.97` / `59.94` with the 10-minute rule), and `Musical` (partitioning step selection across tempo/time-signature segments while preserving phase).
   - Emits zero-allocation `RulerLabel` enum payloads formatted into caller stack buffers by UI adapters.

### Frame bracketing and snap ranking

Frame snapping brackets the original Q64.64 candidate with exact rational frame indices. Split the whole and fractional limbs before multiplying by the frame numerator. Euclidean division by `ticks_per_second * den` gives the lower index even at negative times. Advance the upper index only when a remainder or fractional limb survives. Project each side independently, round half ticks away from zero and narrow the resulting tick. This keeps a valid neighbor available near the limits of `i64`.

`TickReal::diff_signed_u128` supplies the exact magnitude for ranking, including sub-tick differences across the signed range. Pixel distances determine acquisition and release radii. A retained target has hysteresis, and `SnapRanking` orders eligible candidates by distance or priority first.

### Multi-level event projection

Nested traversal carries directed endpoints, open/closed flags and reduced `i128` rational times across rate conversions, linear speeds, offsets and lap reflections. Cross-cancellation precedes checked multiplication. Project a child event back through its ancestor chain before flooring the result to Q64.64. This preserves boundary ownership when a host splits a traversal into adjacent steps. Nonlinear warp crossings use the original knot pair and identified monotone branch for a repeatable inverse. Unrepresentable arithmetic returns `ArithmeticOverflow`.

## Consequences & Trade-offs
- **Gains**: Bit-exact frame/audio/NTSC alignment, shift-invariant ±414-year arithmetic, full DAW-grade variable tempo integration in `no_std + alloc`, and zero-pop continuous ruler zooming.
- **Costs**: `dopesheet-core` depends on pure-Rust `libm` (`0.2`, MIT/Apache-2.0) for `no_std` transcendental math (`log`, `log1p`, `expm1`, `sin`, `cos`, `acos`, `sqrt`).

## Considered Options
- **OTIO `RationalTime(f64, f64)`**: Rejected because float timestamps require global epsilon tolerances and break `Ord` binary search.
- **`fixed` + `typenum` crates**: Rejected to keep `dopesheet-core` zero-bloat and fast-compiling with custom limb-safe `TickReal(i128)`.
