# Dopesheet Studio Playground

A zero-bundler 3-column HTML5 Canvas2D Studio powered by [`dopesheet-wasm`](../../crates/dopesheet-wasm/README.md) **Schema 6 (`91` typed-array buffers `0..=90`)**. The flagship demo opens in Split view with a 100,000-key M4 mocap channel, semantic `KeyframeType` markers, weighted tangents, `ColorRgba` HDR gradient ramp, `Discrete` state bands, `Quat` Graph Editor with `±q` seam badges, NLE clips with crossfades, TimeWarp curve overlay, drillable SubSequence clip, `RULER_PINNED` range markers, sticky pinned rows, optional Dual Ruler strip, interactive WorkRange ribbon, Auto-Key, and Retime Pivot controls.

## Run locally

Install the Rust `wasm32-unknown-unknown` target and `wasm-pack` (or `wasm-bindgen` CLI `0.2.132`).

```sh
wasm-pack build crates/dopesheet-wasm --target web --out-dir ../../examples/web-playground/pkg --release
python -m http.server 8000 --directory examples/web-playground
```

Open <http://127.0.0.1:8000/> in a modern browser. `pkg/` is generated locally and gitignored — the app runs directly as an ES module with no npm install or bundler.

## Controls

| Action | Input |
| --- | --- |
| Focus regions (`Outliner` / `Canvas` / `Inspector`) | `Tab` / `Shift+Tab` |
| Outliner filter, pin, rename & drag-paint | Filter chips (`All`, `Curves`, `Quat`, `Disc`, `Clips`, `Mark`, `fx`, `Lock`), UTF-8 search, `F2` / double-click to rename, drag across `M`/`S`/`L` buttons |
| Edit keys, tangents, clips & TimeWarp | Drag keys, tangent handles, clip bodies/edges, or marker edges; switch tools (`Select`, `Trim`, `Roll`, `Ripple`, `Razor`, `Slip`, `Slide`) |
| SubSequence drill-in & breadcrumbs | Double-click a SubSequence clip (or right-click -> `Drill Into Sub-Sequence`); click breadcrumbs or press `Escape` to pop |
| Context menu & curve tools | Right-click canvas for context menu; toolbar controls for Extrapolation, Quat Graph mode, Curve Isolation, Ghost reference curves, Euler Filter, and `Push/Pull` Curve Sculpt |
| Scrub, pan, zoom & range bars | Drag ruler or Time/Value RangeBars; middle-drag or Alt-drag to pan; wheel to zoom time, `Shift+wheel` to zoom values |
| Transport, history & archive | `Space` play/pause, `Ctrl+Z` / `Ctrl+Y` undo/redo, `F` fit all, `Import .dsbin` / `Export .dsbin` |

The footer HUD reports the largest track's key count, visible M4 point count, snapshot rebuild time, animation frame rate (`Idle (0 Hz)` when stationary), and Schema 6 (`91 bufs`).
