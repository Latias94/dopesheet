# Dopesheet Studio Playground

A standalone Canvas2D editor for the Dopesheet WebAssembly bindings. The studio opens in Split view with a 100,000-key mocap channel, editable Bézier and easing curves, a clip crossfade, a ping-pong audio preview, and musical cues.

## Run locally

Install the Rust `wasm32-unknown-unknown` target and use `wasm-bindgen` CLI `0.2.130`.

From the repository root, build the module into your isolated Cargo target directory. Set `CARGO_TARGET_DIR` if your workstation does not already supply it.

```text
cargo build -p dopesheet-wasm --target wasm32-unknown-unknown --release
```

Run `wasm-bindgen` with the resulting `.wasm` path. For PowerShell with `CARGO_TARGET_DIR` set, the command is:

```powershell
wasm-bindgen --target web --out-dir examples/web-playground/pkg "$env:CARGO_TARGET_DIR/wasm32-unknown-unknown/release/dopesheet_wasm.wasm"
```

Serve the example directory and open <http://localhost:8000/> in a modern browser.

```text
python -m http.server 8000 --directory examples/web-playground
```

`pkg/` is generated locally. Keep its JavaScript, types, and `.wasm` files out of commits. The app runs directly as an ES module with no npm install or bundler.

## Controls

| Action | Input |
| --- | --- |
| Select a track | Click its outliner row. Shift adds tracks and Ctrl or Command toggles. |
| Edit keys, tangents, or clips | Drag a key, graph handle, clip body, or clip edge. |
| Scrub and select | Drag the ruler to scrub, or drag empty editor space to marquee-select. Escape cancels an active gesture. |
| Pan and zoom | Middle-drag or Alt-drag to pan. Wheel to zoom time and Shift+wheel to zoom values. Wheel over the outliner to scroll its rows. |
| Transport and history | Space plays/pauses. Ctrl+Z and Ctrl+Y undo and redo. Press F to fit the whole document. |
| Curve processing | Select a scalar curve, then Simplify or Bake. Pos.X offers Stepped and Wave modifier toggles. |
| Archive | Export the committed `.dsbin` or import one up to 64 MiB. |

The HUD shows the largest track's key count, the visible M4 point count, snapshot rebuild time, and animation frame rate. The key count tooltip shows the full document count.
