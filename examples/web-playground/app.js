const element = (id) => document.getElementById(id);
const canvas = element("timeline");
const context = canvas.getContext("2d", { alpha: false });
const staticCanvas = document.createElement("canvas");
const staticContext = staticCanvas.getContext("2d", { alpha: false });
const interactionCanvas = document.createElement("canvas");
const interactionContext = interactionCanvas.getContext("2d", { alpha: false });
const tracks = element("track-rows");
const decoder = new TextDecoder();
const integers = new Intl.NumberFormat("en-US");
const mono = '"Cascadia Mono", Consolas, monospace';
const sans = '"Segoe UI", system-ui, sans-serif';
const maxImportBytes = 64 * 1024 * 1024;
const tangentDash = [3, 3];
const guideDash = [4, 3];
const extrapDash = [6, 4];
const ghostDash = [5, 4];
const solid = [];
const HOVER_NONE = 0xffffffff;

// Single declarative Schema 6 buffer registry (exact IDs 0..=90, 91 buffers).
const SCHEMA6_REGISTRY = [
  [0, "rows", Float32Array],
  [1, "row_data", Uint32Array],
  [2, "track_names", Uint8Array],
  [3, "keys_xy", Float32Array],
  [4, "key_ids", Uint32Array],
  [5, "summary_keys", Float32Array],
  [6, "summary_data", Uint32Array],
  [7, "density_spans", Float32Array],
  [8, "density_data", Uint32Array],
  [9, "curve_lines", Float32Array],
  [10, "curve_data", Uint32Array],
  [11, "polyline_points", Float32Array],
  [12, "m4_strips", Uint32Array],
  [13, "m4_points", Float32Array],
  [14, "graph_keys", Float32Array],
  [15, "graph_key_ids", Uint32Array],
  [16, "tangent_handles", Float32Array],
  [17, "tangent_data", Uint32Array],
  [18, "clips", Float32Array],
  [19, "clip_data", Uint32Array],
  [20, "clip_labels", Uint8Array],
  [21, "media_segments", Float32Array],
  [22, "media_segment_data", Uint32Array],
  [23, "crossfades", Float32Array],
  [24, "crossfade_data", Uint32Array],
  [25, "markers", Float32Array],
  [26, "marker_data", Uint32Array],
  [27, "marker_labels", Uint8Array],
  [28, "ruler_ticks", Float32Array],
  [29, "ruler_data", Uint32Array],
  [30, "ruler_labels", Uint8Array],
  [31, "playhead_x", Float32Array],
  [32, "loop_range", Float32Array],
  [33, "snap_guides", Float32Array],
  [34, "snap_guide_data", Uint32Array],
  [35, "marquee_rect", Float32Array],
  [36, "crossfade_envelopes", Uint32Array],
  [37, "row_indices", Uint32Array],
  [38, "row_content_y", Float32Array],
  [39, "retime_cage", Float32Array],
  [40, "m4_spans", Float32Array],
  [41, "selected_rows", Uint32Array],
  [42, "selected_dopesheet_keys", Uint32Array],
  [43, "selected_clips", Uint32Array],
  [44, "selected_markers", Uint32Array],
  [45, "selected_curve_segments", Uint32Array],
  [46, "selected_graph_keys", Uint32Array],
  [47, "summary_selections", Uint32Array],
  [48, "dense_graph_keys", Float32Array],
  [49, "dense_graph_key_ids", Uint32Array],
  [50, "hover_target", Uint32Array],
  [51, "curve_ranges", Uint32Array],
  [52, "dirty_ranges", Uint32Array],
  [53, "selected_dense_graph_keys", Uint32Array],
  [54, "hold_spans", Float32Array],
  [55, "hold_span_data", Uint32Array],
  [56, "clip_fades", Float32Array],
  [57, "clip_fade_data", Uint32Array],
  [58, "curve_key_lod_alpha", Uint8Array],
  [59, "ghost_keys", Float32Array],
  [60, "ghost_key_data", Uint32Array],
  [61, "value_snap_guide", Float32Array],
  [62, "loop_selection", Float32Array],
  [63, "work_range", Float32Array],
  [64, "hover_time", Float32Array],
  [65, "hover_time_data", Uint32Array],
  [66, "drag_feedback", Float32Array],
  [67, "drag_feedback_data", Uint32Array],
  [68, "ripple_ghosts", Float32Array],
  [69, "ripple_ghost_data", Uint32Array],
  [70, "ghost_curve_segments", Uint32Array],
  [71, "ghost_polyline_points", Float32Array],
  [72, "razor_guide", Float32Array],
  [73, "razor_guide_data", Uint32Array],
  [74, "color_strips", Float32Array],
  [75, "color_strip_data", Uint32Array],
  [76, "color_stops", Float32Array],
  [77, "discrete_bands", Float32Array],
  [78, "discrete_band_data", Uint32Array],
  [79, "discrete_labels", Uint8Array],
  [80, "quat_discontinuities", Float32Array],
  [81, "quat_discontinuity_data", Uint32Array],
  [82, "ruler_markers", Uint32Array],
  [83, "ruler_marker_labels", Uint8Array],
  [84, "curve_flags", Uint8Array],
  [85, "overlay_ranges", Float32Array],
  [86, "clip_warp_points", Float32Array],
  [87, "clip_warp_point_data", Uint32Array],
  [88, "secondary_ruler_ticks", Float32Array],
  [89, "secondary_ruler_data", Uint32Array],
  [90, "secondary_ruler_labels", Uint8Array],
];

const buffers = {};
const bufferList = [];
const trackColorMap = new Map();
const rowDimMap = new Map();
const pinnedTrackIdSet = new Set();
const pinnedRowIndexSet = new Set();
const curveSegmentFlagsMap = new Map();

let studio;
let palette = null;
let width = 0;
let height = 0;
let dpr = 0;
let playing = false;
let dirty = true;
let pointer = null;
let capturedMask = 0;
let lastPointer = null;
let fullResyncRequired = true;
let lastInstanceId;
let lastStaticRev;
let lastRowsRev;
let lastPlayheadRev;
let lastOverlayRev;
let lastInteractionRev;
let lastSelectionRev;
let lastSeekRev;
let rafId = null;
let delayTimerId = null;
let lastFrame = 0;
let fpsStart = 0;
let fpsFrames = 0;
let sourcePeriod = 1n;
let sourceUnitsPerSecond = 1;
let ticksPerSecond = 705_600_000;
let activeDrawerTab = "inspector";
let lastPanelsSignature = "";
let contextMenuStamp = null;
let lastOutlinerStampToken = "";
let lastInspectorStampToken = "";
let inspectorUsesFallbackTick = false;
let inspectorRenderedTick = null;

const REGION_NAMES = ["toolbar", "breadcrumb", "outliner", "canvas", "inspector"];
let activeStudioRegion = "canvas";

// Outliner filter chip & inline rename state
let chipKindMask = 0;
let chipModifiersOnly = false;
let chipLockedFilter = -1; // -1=Any, 1=Locked, 0=Unlocked
let suppressOutlinerClick = false;
let renameState = null; // { trackIdx, trackGen, stampToken }

// Unified single-owner panel drag controller governing ALL panel drags
// (`compoundSlider`, `colorPicker`, `sculptSlider`, `timeBar`, `valueBar`, `flagPaint`).
// Starting any new drag cleanly settles any prior drag, binds pointer capture + lifecycle
// listeners uniformly, and intercepts `Escape` / `window.blur` without leaking to canvas.
const ActivePanelDrag = (() => {
  let current = null;
  let boundTarget = null;
  let boundListeners = null;

  function releaseCapture(drag) {
    if (drag?.target && drag.pointerId !== null && drag.target.hasPointerCapture?.(drag.pointerId)) {
      try { drag.target.releasePointerCapture(drag.pointerId); } catch { /* ignore */ }
    }
  }

  function unbindListeners() {
    if (boundTarget && boundListeners) {
      for (const [type, fn] of boundListeners) {
        boundTarget.removeEventListener(type, fn);
      }
    }
    boundTarget = null;
    boundListeners = null;
  }

  function settle(mode) {
    if (!current) return false;
    const drag = current;
    current = null;
    unbindListeners();
    releaseCapture(drag);
    try {
      if (mode === "commit") drag.onCommit?.();
      else drag.onCancel?.();
    } finally {
      drag.onCleanup?.();
    }
    return true;
  }

  return {
    get active() { return current; },
    isActive() { return current !== null; },
    isKind(kind) { return current?.kind === kind; },
    matches(kind, target = null, pointerId = null) {
      if (!current || current.kind !== kind) return false;
      if (target !== null && current.target !== target) return false;
      if (pointerId !== null && current.pointerId !== pointerId) return false;
      return true;
    },
    settlePrior(mode = "auto") {
      if (!current) return false;
      const resolved = mode === "auto"
        ? (current.kind === "colorPicker" ? "commit" : "cancel")
        : mode;
      return settle(resolved);
    },
    begin(descriptor, priorMode = "auto") {
      if (current) this.settlePrior(priorMode);
      current = descriptor;
      const { target, pointerId } = descriptor;
      if (target && pointerId !== null) {
        try { target.setPointerCapture(pointerId); } catch { /* ignore */ }
        const onPointerUp = (ev) => {
          if (current !== descriptor || ev.pointerId !== pointerId) return;
          ev.stopPropagation();
          settle("commit");
        };
        const onCancelEvent = (ev) => {
          if (current !== descriptor || (ev.pointerId !== undefined && ev.pointerId !== pointerId)) return;
          settle("cancel");
        };
        boundTarget = target;
        boundListeners = [
          ["pointerup", onPointerUp],
          ["pointercancel", onCancelEvent],
          ["lostpointercapture", onCancelEvent],
        ];
        for (const [type, fn] of boundListeners) {
          target.addEventListener(type, fn);
        }
      }
      return descriptor;
    },
    commit() { return settle("commit"); },
    cancel() { return settle("cancel"); },
    handleEscape(event) {
      if (!current) return false;
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation?.();
      settle("cancel");
      return true;
    },
  };
})();

function applyTheme(presetCode) {
  palette = JSON.parse(studio.palette_json(presetCode));
  const root = document.documentElement;
  root.dataset.theme = presetCode === 1 ? "light" : presetCode === 2 ? "contrast" : "dark";
  const cssMap = {
    "--canvas": palette.canvas,
    "--header": palette.header,
    "--row": palette.row,
    "--alt-row": palette.alternate_row,
    "--group-row": palette.group_row,
    "--selected-row": palette.selected_row,
    "--hover-row": palette.hover_row,
    "--border": palette.border,
    "--text": palette.text,
    "--muted-text": palette.muted_text,
    "--playhead": palette.playhead,
    "--selection": palette.selection,
    "--selection-fill": palette.selection_fill,
    "--hover-accent": palette.hover_accent,
    "--loop-active": palette.loop_active,
    "--retime": palette.retime,
    "--modifier": palette.modifier,
    "--mute-active": palette.mute_active,
    "--solo-active": palette.solo_active,
    "--lock-active": palette.lock_active,
    "--constraint-wall": palette.constraint_wall,
    "--search-highlight": palette.search_highlight,
  };
  for (const [prop, val] of Object.entries(cssMap)) root.style.setProperty(prop, val);
  lastStaticRev = undefined;
  rebuildTrackColors();
  requestRender();
}

function prepareBuffers() {
  if (studio.schema_version() !== 6) {
    throw new Error(`Dopesheet Studio requires snapshot schema 6 (got ${studio.schema_version()}).`);
  }
  if (studio.buffer_count() !== 91 || SCHEMA6_REGISTRY.length !== 91) {
    throw new Error(`Schema 6 requires exactly 91 buffers (got ${studio.buffer_count()}).`);
  }
  for (const [id, expectedName, ArrayType] of SCHEMA6_REGISTRY) {
    const actualName = studio.buffer_name(id);
    if (actualName !== expectedName || buffers[expectedName]) {
      throw new Error(`Schema 6 registry mismatch at buffer ${id}: expected ${expectedName}, got ${actualName}`);
    }
    const entry = {
      data: new ArrayType(0),
      length: 0,
      stride: studio[`${expectedName}_stride`](),
    };
    buffers[expectedName] = entry;
    bufferList[id] = entry;
  }
}

function reserve(buf, total) {
  if (total <= buf.data.length) return;
  const grown = new buf.data.constructor(Math.max(total, buf.data.length * 2, 32));
  grown.set(buf.data.subarray(0, buf.length));
  buf.data = grown;
}

function syncBuffers() {
  const patches = buffers.dirty_ranges;
  const count = studio.dirty_ranges_len();
  reserve(patches, count);
  if (count % 4 || (count && studio.copy_dirty_ranges_into(patches.data) !== count)) {
    throw new Error("Invalid snapshot patch list");
  }
  patches.length = count;
  const ranges = patches.data;
  for (let i = 0; i < count; i += 4) {
    const id = ranges[i];
    const start = ranges[i + 1];
    const len = ranges[i + 2];
    const total = ranges[i + 3];
    const buf = bufferList[id];
    if (!buf || buf === patches || start + len > total) throw new Error(`Invalid patch for buffer ${id}`);
    reserve(buf, total);
    if (len && studio.copy_range_into(id, start, len, start ? buf.data.subarray(start) : buf.data) !== len) {
      throw new Error(`Cannot copy buffer ${id}`);
    }
    buf.length = total;
  }
}

function label(buffer, offset, length) {
  if (!length) return "";
  return decoder.decode(buffer.data.subarray(offset, offset + length));
}

function roleColor(roleCode) {
  if (!palette) return null;
  if (roleCode === 1 || roleCode === 5) return palette.axis_colors[0];
  if (roleCode === 2 || roleCode === 6) return palette.axis_colors[1];
  if (roleCode === 3 || roleCode === 7) return palette.axis_colors[2];
  if (roleCode === 4 || roleCode === 8) return palette.axis_colors[3];
  return null;
}

function resolveRowColor(trackIndex, kind, flags) {
  const fromRole = roleColor((flags >>> 12) & 0xf);
  if (fromRole) return fromRole;
  if (kind === 0) return palette.muted_text;
  if (kind === 4) return palette.clip;
  if (kind === 5) return palette.marker;
  return palette.curve_colors[trackIndex % palette.curve_colors.length];
}

function resolveDiscreteColor(token) {
  if ((token & 0x80000000) !== 0) {
    return "#" + (token & 0xffffff).toString(16).padStart(6, "0");
  }
  const arr = palette.discrete_palette ?? palette.curve_colors;
  return arr[token % arr.length];
}

function resolveMarkerColor(token) {
  if (token === 0) return palette.marker;
  if ((token & 0x80000000) !== 0) {
    return "#" + (token & 0xffffff).toString(16).padStart(6, "0");
  }
  const arr = palette.marker_palette ?? palette.curve_colors;
  return arr[(token - 1) % arr.length];
}

function resolveKeyframeTypeColor(keyType, fallback) {
  if (keyType === 1) return palette.key_breakdown ?? fallback;
  if (keyType === 2) return palette.key_extreme ?? fallback;
  if (keyType === 3) return palette.key_jitter ?? fallback;
  if (keyType === 4) return palette.key_moving_hold ?? fallback;
  return fallback;
}

function resolveSeriesColor(trackIdx, seriesKind) {
  if (seriesKind >= 1 && seriesKind <= 4) {
    return palette.quat_colors?.[seriesKind - 1] ?? palette.axis_colors[seriesKind - 1];
  }
  if (seriesKind === 5) return palette.quat_velocity ?? palette.modifier;
  return trackColor(trackIdx);
}

function rebuildTrackColors() {
  trackColorMap.clear();
  rowDimMap.clear();
  pinnedTrackIdSet.clear();
  pinnedRowIndexSet.clear();
  if (!palette || !buffers.row_data) return;
  const { row_data: info, row_indices: indices } = buffers;
  for (let r = 0, m = 0; m < info.length; r++, m += info.stride) {
    const idx = info.data[m];
    const kind = info.data[m + 3];
    const flags = info.data[m + 4];
    trackColorMap.set(idx, resolveRowColor(idx, kind, flags));
    rowDimMap.set(idx, Boolean(flags & ((1 << 6) | (1 << 7))));
    if (flags & (1 << 11)) {
      pinnedTrackIdSet.add(idx);
      if (r < indices.length) pinnedRowIndexSet.add(indices.data[r]);
    }
  }
}

function rebuildCurveFlagsLookup() {
  curveSegmentFlagsMap.clear();
  const { curve_ranges: ranges, curve_flags: flags } = buffers;
  for (let c = 0, r = 0; r < ranges.length; c++, r += ranges.stride) {
    const f = c < flags.length ? flags.data[c] : 0;
    const segStart = ranges.data[r + 2];
    const segLen = ranges.data[r + 3];
    for (let s = segStart; s < segStart + segLen; s++) {
      curveSegmentFlagsMap.set(s, f);
    }
  }
}

function trackColor(index) {
  return trackColorMap.get(index) ?? palette.curve_colors[index % palette.curve_colors.length];
}

function isTrackDimmed(index) {
  return rowDimMap.get(index) === true;
}

function signedTick(data, offset) {
  const lo = BigInt(data[offset]);
  const hi = BigInt(data[offset + 1]);
  return BigInt.asIntN(64, (hi << 32n) | lo);
}

function formatTickSeconds(ticksBigInt, signed = false) {
  const secs = Number(ticksBigInt) / ticksPerSecond;
  if (!Number.isFinite(secs)) return "--";
  const prefix = signed && secs >= 0 ? "+" : "";
  return `${prefix}${secs.toFixed(2)}s`;
}

function strokeLine(x0, y0, x1, y1) {
  context.beginPath();
  context.moveTo(x0, y0);
  context.lineTo(x1, y1);
  context.stroke();
}

function clipRect(x, y, w, h) {
  context.beginPath();
  context.rect(x, y, w, h);
  context.clip();
}

function drawRowsPass(wantPinned) {
  const { rows, row_data: info, row_indices } = buffers;
  for (let i = 0, m = 0; i < rows.length; i += rows.stride, m += info.stride) {
    const flags = info.data[m + 4];
    const isPinned = (flags & (1 << 11)) !== 0;
    if (isPinned !== wantPinned) continue;
    const y = rows.data[i];
    const h = rows.data[i + 1];
    const kind = info.data[m + 3];
    const r = i / rows.stride;
    context.fillStyle = isPinned
      ? palette.group_row
      : kind === 0 ? palette.group_row : row_indices.data[r] % 2 ? palette.alternate_row : palette.row;
    context.fillRect(0, y, width, h);
    if (isPinned) {
      context.globalAlpha = 0.08;
      context.fillStyle = palette.selection;
      context.fillRect(0, y, width, h);
      context.globalAlpha = 1;
    }
    if (flags & ((1 << 6) | (1 << 7))) {
      context.globalAlpha = 0.28;
      context.fillStyle = palette.canvas;
      context.fillRect(0, y, width, h);
      context.globalAlpha = 1;
    }
    context.fillStyle = palette.border;
    context.globalAlpha = 0.45;
    context.fillRect(0, y + h - 1, width, 1);
    context.globalAlpha = 1;
  }
}

function drawRows(top, bottom, pinnedH = 0) {
  const scrollTop = Math.min(bottom, top + Math.max(0, pinnedH));
  if (bottom > scrollTop) {
    context.save();
    clipRect(0, scrollTop, width, bottom - scrollTop);
    drawRowsPass(false);
    context.restore();
  }
  if (scrollTop > top) {
    context.save();
    clipRect(0, top, width, scrollTop - top);
    drawRowsPass(true);
    context.restore();
  }
}

function drawRulerMarkers(rulerHeight) {
  const { ruler_markers: rm, ruler_marker_labels: labels } = buffers;
  if (!rm.length) return;
  const f32 = new Float32Array(rm.data.buffer, rm.data.byteOffset, rm.length);
  const laneH = 11;
  const baseY = 9;
  context.save();
  clipRect(0, baseY, width, Math.max(0, rulerHeight - baseY - 1));
  context.font = `600 9.5px ${sans}`;
  context.textBaseline = "middle";
  for (let i = 0; i < rm.length; i += rm.stride) {
    const x0 = f32[i];
    const x1 = f32[i + 1];
    const lane = rm.data[i + 6];
    const color = resolveMarkerColor(rm.data[i + 7]);
    const text = label(labels, rm.data[i + 8], rm.data[i + 9]);
    const y = baseY + lane * (laneH + 1);
    const span = Math.max(6, x1 - x0);
    context.fillStyle = color;
    context.globalAlpha = 0.26;
    context.fillRect(x0, y, span, laneH);
    context.globalAlpha = 0.92;
    context.fillRect(x0, y, span, 2);
    context.fillRect(x0, y, 2, laneH);
    if (x1 > x0 + 2) context.fillRect(x1 - 2, y, 2, laneH);
    if (span >= 18 && text) {
      context.fillStyle = palette.text;
      const sx = Math.max(x0 + 4, 4);
      const maxW = Math.min(x1, width) - sx - 4;
      if (maxW > 12) context.fillText(text, sx, y + laneH * 0.55, maxW);
    }
  }
  context.restore();
}

function drawRuler(primaryTop, secondaryHeight = 0) {
  const {
    ruler_ticks: ticks, ruler_data: info, ruler_labels: labels,
    secondary_ruler_ticks: secTicks, secondary_ruler_data: secInfo, secondary_ruler_labels: secLabels,
  } = buffers;
  const effTop = primaryTop + secondaryHeight;
  context.fillStyle = palette.header;
  context.fillRect(0, 0, width, primaryTop);
  context.font = `10.5px ${mono}`;
  context.textBaseline = "middle";
  context.lineWidth = 1;
  let labelRight = 0;
  for (let i = 0, m = 0; i < ticks.length; i += ticks.stride, m += info.stride) {
    const x = Math.floor(ticks.data[i]) + 0.5;
    const tier = info.data[m + 2];
    const strength = ticks.data[i + 1];
    const alpha = ticks.data[i + 2];
    context.globalAlpha = strength * (tier === 2 ? 0.42 : tier === 1 ? 0.22 : 0.12);
    context.strokeStyle = tier === 2 ? palette.grid : palette.grid_minor;
    strokeLine(x, effTop, x, height);
    context.globalAlpha = strength;
    context.strokeStyle = tier === 2 ? palette.grid : palette.grid_minor;
    strokeLine(x, primaryTop - (tier === 2 ? 10 : tier === 1 ? 7 : 4), x, primaryTop);
    if (alpha > 0.15 && info.data[m + 4] && x + 4 >= labelRight) {
      const text = label(labels, info.data[m + 3], info.data[m + 4]);
      const textWidth = context.measureText(text).width;
      if (x + 4 + textWidth <= width) {
        context.globalAlpha = alpha;
        context.fillStyle = tier === 2 ? palette.text : palette.muted_text;
        context.fillText(text, x + 4, primaryTop - 11);
        labelRight = x + 4 + textWidth + 8;
      }
    }
  }
  context.globalAlpha = 1;
  drawRulerMarkers(primaryTop);
  context.fillStyle = palette.border;
  context.fillRect(0, primaryTop - 1, width, 1);

  // Dual-ruler secondary strip (Schema 6 buffers 88..=90)
  if (secondaryHeight > 0) {
    context.save();
    clipRect(0, primaryTop, width, secondaryHeight);
    context.fillStyle = palette.row;
    context.fillRect(0, primaryTop, width, secondaryHeight);
    context.fillStyle = palette.header;
    context.globalAlpha = 0.55;
    context.fillRect(0, primaryTop, width, secondaryHeight);
    context.globalAlpha = 1;
    context.font = `9.5px ${mono}`;
    context.textBaseline = "middle";
    context.lineWidth = 1;
    let secLabelRight = 0;
    for (let i = 0, m = 0; i < secTicks.length; i += secTicks.stride, m += secInfo.stride) {
      const x = Math.floor(secTicks.data[i]) + 0.5;
      const tier = secInfo.data[m + 2];
      const strength = secTicks.data[i + 1];
      const alpha = secTicks.data[i + 2];
      context.globalAlpha = strength * 0.85;
      context.strokeStyle = tier === 2 ? palette.grid : palette.grid_minor;
      strokeLine(x, effTop - (tier === 2 ? 7 : tier === 1 ? 5 : 3), x, effTop);
      if (alpha > 0.15 && secInfo.data[m + 4] && x + 4 >= secLabelRight) {
        const text = label(secLabels, secInfo.data[m + 3], secInfo.data[m + 4]);
        const textWidth = context.measureText(text).width;
        if (x + 4 + textWidth <= width) {
          context.globalAlpha = alpha * 0.92;
          context.fillStyle = tier === 2 ? palette.muted_text : palette.muted_text;
          context.fillText(text, x + 4, primaryTop + secondaryHeight * 0.48);
          secLabelRight = x + 4 + textWidth + 8;
        }
      }
    }
    context.globalAlpha = 1;
    context.fillStyle = palette.border;
    context.fillRect(0, effTop - 1, width, 1);
    context.restore();
  }
}

function drawKey(x, y, size, interpolation, color, flags, alpha = 1) {
  const prevAlpha = context.globalAlpha;
  context.globalAlpha = prevAlpha * alpha;
  const selected = (flags & 1) !== 0;
  const hovered = (flags & 2) !== 0;
  const keyType = (flags >>> 8) & 0x7;
  const fill = selected ? palette.selection : resolveKeyframeTypeColor(keyType, color);
  const s = keyType === 1 ? size * 0.8 : keyType === 2 ? size * 1.18 : size;
  context.fillStyle = fill;
  context.strokeStyle = hovered ? palette.hover_accent : selected ? palette.text : palette.canvas;
  context.lineWidth = hovered ? 1.6 : 1;
  context.beginPath();
  if (keyType === 3) {
    // Jitter: crisp upward triangle
    context.moveTo(x, y - s * 1.1);
    context.lineTo(x + s, y + s * 0.8);
    context.lineTo(x - s, y + s * 0.8);
    context.closePath();
  } else if (interpolation === 0 || keyType === 4) {
    context.rect(x - s * 0.8, y - s * 0.8, s * 1.6, s * 1.6);
  } else if (interpolation === 3) {
    context.arc(x, y, s * 0.84, 0, Math.PI * 2);
  } else {
    context.moveTo(x, y - s);
    context.lineTo(x + s, y);
    context.lineTo(x, y + s);
    context.lineTo(x - s, y);
    context.closePath();
  }
  context.fill();
  context.stroke();
  if (keyType === 4) {
    // MovingHold inner core mark
    context.fillStyle = palette.canvas;
    context.fillRect(x - s * 0.32, y - s * 0.32, s * 0.64, s * 0.64);
  }
  if (flags & 4) {
    context.fillStyle = palette.canvas;
    context.fillRect(x - 1, y - 2, 2, 4);
  }
  context.globalAlpha = prevAlpha;
}

function drawColorStrips(wantPinned = null) {
  const { color_strips: strips, color_strip_data: sdata, color_stops: stops } = buffers;
  if (!strips.length) return;
  for (let i = 0, m = 0; i < strips.length; i += strips.stride, m += sdata.stride) {
    if (wantPinned !== null) {
      const rowIdx = sdata.data[m + 2];
      if (pinnedRowIndexSet.has(rowIdx) !== wantPinned) continue;
    }
    const x0 = strips.data[i];
    const x1 = strips.data[i + 1];
    const y = strips.data[i + 2] + 4;
    const h = Math.max(4, strips.data[i + 3] - 8);
    if (x1 <= x0) continue;
    const stopStart = sdata.data[m + 3];
    const stopLen = sdata.data[m + 4];
    if (!stopLen) continue;
    const grad = context.createLinearGradient(x0, 0, x1, 0);
    const hdrXs = [];
    for (let s = 0; s < stopLen; s++) {
      const k = (stopStart + s) * stops.stride;
      const u = Math.max(0, Math.min(1, stops.data[k]));
      const r = Math.round(stops.data[k + 1] * 255);
      const g = Math.round(stops.data[k + 2] * 255);
      const b = Math.round(stops.data[k + 3] * 255);
      const a = stops.data[k + 4];
      grad.addColorStop(u, `rgba(${r},${g},${b},${a.toFixed(3)})`);
      if (stops.data[k + 5] >= 0.5) hdrXs.push(x0 + (x1 - x0) * u);
    }
    context.save();
    context.beginPath();
    context.roundRect(x0, y, x1 - x0, h, 3);
    context.fillStyle = grad;
    context.fill();
    context.strokeStyle = palette.border;
    context.lineWidth = 1;
    context.stroke();
    // Draw bright HDR peak ticks on stops exceeding SDR [0..1]
    if (hdrXs.length) {
      context.strokeStyle = palette.playhead;
      context.lineWidth = 2;
      for (const hx of hdrXs) strokeLine(hx, y - 2, hx, y + 5);
    }
    context.restore();
  }
}

function drawDiscreteBands(wantPinned = null) {
  const { discrete_bands: bands, discrete_band_data: bdata, discrete_labels: labels } = buffers;
  if (!bands.length) return;
  context.save();
  context.font = `600 10.5px ${sans}`;
  context.textBaseline = "middle";
  for (let i = 0, m = 0; i < bands.length; i += bands.stride, m += bdata.stride) {
    const trackIdx = bdata.data[m];
    if (wantPinned !== null && pinnedTrackIdSet.has(trackIdx) !== wantPinned) continue;
    const x0 = bands.data[i];
    const x1 = bands.data[i + 1];
    const y = bands.data[i + 2] + 4;
    const h = Math.max(4, bands.data[i + 3] - 8);
    const span = x1 - x0;
    if (span <= 0.5) continue;
    const dimmed = isTrackDimmed(trackIdx);
    const color = resolveDiscreteColor(bdata.data[m + 6]);
    const text = label(labels, bdata.data[m + 9], bdata.data[m + 10]);
    context.globalAlpha = dimmed ? 0.14 : 0.28;
    context.fillStyle = color;
    context.beginPath();
    context.roundRect(x0, y, span, h, 3);
    context.fill();
    context.globalAlpha = dimmed ? 0.4 : 0.9;
    context.strokeStyle = color;
    context.lineWidth = 1;
    context.stroke();
    context.fillStyle = color;
    context.fillRect(x0, y, Math.min(3, span), h);
    if (text && span > 18) {
      // Sticky left-aligned UTF-8 label stays visible when span starts off-screen left
      const sx = Math.max(x0 + 6, 6);
      const maxW = Math.min(x1, width) - sx - 5;
      if (maxW > 12) {
        context.globalAlpha = dimmed ? 0.5 : 0.95;
        context.fillStyle = palette.text;
        context.fillText(text, sx, y + h * 0.52, maxW);
      }
    }
  }
  context.restore();
}

function drawClipWarpPoints(wantPinned = null) {
  const { clip_warp_points: pts, clip_warp_point_data: pdata, clips, clip_data: cdata } = buffers;
  if (!pts.length) return;
  const clipBounds = new Map();
  for (let i = 0, m = 0; i < clips.length; i += clips.stride, m += cdata.stride) {
    if (wantPinned !== null && pinnedTrackIdSet.has(cdata.data[m]) !== wantPinned) continue;
    clipBounds.set(`${cdata.data[m + 2]}:${cdata.data[m + 3]}`, {
      y: clips.data[i + 2] + 6,
      h: Math.max(4, clips.data[i + 3] - 12),
    });
  }
  // Group consecutive warp points by clip_id
  const groups = new Map();
  for (let i = 0, m = 0; i < pts.length; i += pts.stride, m += pdata.stride) {
    const key = `${pdata.data[m + 2]}:${pdata.data[m + 3]}`;
    const box = clipBounds.get(key);
    if (!box) continue;
    let arr = groups.get(key);
    if (!arr) { arr = []; groups.set(key, arr); }
    const x = pts.data[i];
    const y = box.y + box.h * (1 - Math.max(0, Math.min(1, pts.data[i + 1])));
    arr.push({ x, y, speed: pts.data[i + 2] });
  }
  context.save();
  context.lineWidth = 1.6;
  context.strokeStyle = palette.retime;
  context.font = `600 9px ${mono}`;
  context.textBaseline = "bottom";
  for (const arr of groups.values()) {
    if (arr.length >= 2) {
      context.beginPath();
      context.moveTo(arr[0].x, arr[0].y);
      for (let k = 1; k < arr.length; k++) context.lineTo(arr[k].x, arr[k].y);
      context.stroke();
    }
    for (const pt of arr) {
      context.fillStyle = palette.retime;
      context.strokeStyle = palette.canvas;
      context.lineWidth = 1;
      context.beginPath();
      context.arc(pt.x, pt.y, 3.3, 0, Math.PI * 2);
      context.fill();
      context.stroke();
      if (Number.isFinite(pt.speed) && Math.abs(pt.speed - 1) > 0.05) {
        context.fillStyle = palette.retime;
        context.fillText(`${pt.speed.toFixed(1)}×`, pt.x + 4, pt.y - 2);
      }
    }
  }
  context.restore();
}

function drawHoldSpans(wantPinned = null) {
  const { hold_spans: holds, hold_span_data: data } = buffers;
  if (!holds.length) return;
  context.lineWidth = 2;
  for (let i = 0, m = 0; i < holds.length; i += holds.stride, m += data.stride) {
    if (wantPinned !== null && pinnedTrackIdSet.has(data.data[m]) !== wantPinned) continue;
    const x0 = holds.data[i];
    const x1 = holds.data[i + 1];
    const y = holds.data[i + 2];
    if (x1 <= x0) continue;
    const dimmed = isTrackDimmed(data.data[m]);
    context.globalAlpha = dimmed ? 0.22 : 0.42;
    context.fillStyle = palette.hold_span;
    context.fillRect(x0, y - 2.5, x1 - x0, 5);
    context.globalAlpha = dimmed ? 0.35 : 0.72;
    context.strokeStyle = palette.hold_span;
    strokeLine(x0, y, x1, y);
  }
  context.globalAlpha = 1;
}

function drawSheetPass(wantPinned) {
  const { density_spans: density, density_data: densityInfo, summary_keys: summaries, summary_data: summaryInfo, keys_xy: keys, key_ids: ids } = buffers;
  const matchTrack = (trackIdx) => wantPinned === null || pinnedTrackIdSet.has(trackIdx) === wantPinned;
  drawColorStrips(wantPinned);
  drawDiscreteBands(wantPinned);
  drawHoldSpans(wantPinned);
  context.fillStyle = palette.loop_active;
  for (let i = 0, m = 0; i < density.length; i += density.stride, m += densityInfo.stride) {
    if (!matchTrack(densityInfo.data[m])) continue;
    const x0 = density.data[i];
    const x1 = density.data[i + 1];
    const y = density.data[i + 2];
    const amount = density.data[i + 3];
    const barHeight = 2 + 9 * amount;
    context.globalAlpha = 0.24 + amount * 0.56;
    context.fillRect(x0, y - barHeight / 2, Math.max(1, x1 - x0 + 0.6), barHeight);
  }
  context.globalAlpha = 1;
  for (let i = 0, m = 0; i < summaries.length; i += summaries.stride, m += summaryInfo.stride) {
    if (!matchTrack(summaryInfo.data[m])) continue;
    const collapsed = (summaryInfo.data[m + 5] & 1) !== 0;
    const x = summaries.data[i];
    const y = summaries.data[i + 1];
    drawKey(x, y, collapsed ? 4.4 : 3.2, 1, collapsed ? palette.text : palette.muted_text, 0, collapsed ? 0.92 : 0.72);
  }
  for (let i = 0, m = 0; i < keys.length; i += keys.stride, m += ids.stride) {
    const trackIdx = ids.data[m];
    if (!matchTrack(trackIdx)) continue;
    const flags = ids.data[m + 7];
    const alpha = isTrackDimmed(trackIdx) ? 0.35 : 1;
    drawKey(keys.data[i], keys.data[i + 1], 5.0, ids.data[m + 6], trackColor(trackIdx), flags, alpha);
  }
  drawClips(wantPinned);
  drawClipWarpPoints(wantPinned);
  drawMarkers(wantPinned);
}

function drawStickyPinnedDivider(y) {
  context.save();
  const grad = context.createLinearGradient(0, y, 0, y + 6);
  grad.addColorStop(0, "rgba(0, 0, 0, 0.34)");
  grad.addColorStop(1, "rgba(0, 0, 0, 0)");
  context.fillStyle = grad;
  context.fillRect(0, y, width, 6);
  context.fillStyle = palette.selection;
  context.globalAlpha = 0.65;
  context.fillRect(0, y - 1, width, 1.5);
  context.restore();
}

function drawSheet(top, bottom, pinnedH = 0) {
  const scrollTop = Math.min(bottom, top + Math.max(0, pinnedH));
  if (pinnedH <= 0) {
    context.save();
    clipRect(0, top, width, bottom - top);
    drawSheetPass(null);
    context.restore();
    return;
  }
  if (bottom > scrollTop) {
    context.save();
    clipRect(0, scrollTop, width, bottom - scrollTop);
    drawSheetPass(false);
    context.restore();
  }
  if (scrollTop > top) {
    context.save();
    clipRect(0, top, width, scrollTop - top);
    drawSheetPass(true);
    context.restore();
    drawStickyPinnedDivider(scrollTop);
  }
}

function q64(data, i) {
  const low = BigInt(data[i]) | BigInt(data[i + 1]) << 32n;
  const high = BigInt(data[i + 2]) | BigInt(data[i + 3]) << 32n;
  return BigInt.asIntN(128, high << 64n | low);
}

function evalFadeCurve(u, kind, exponent) {
  if (kind === 1) return u * u * (3 - 2 * u);
  if (kind === 3 && exponent > 0) return Math.pow(u, exponent);
  return u;
}

function drawFadeWedge(x0, x1, y, h, isOut, curveKind, exponent) {
  const span = x1 - x0;
  if (span <= 0.5) return;
  const steps = Math.max(4, Math.min(24, Math.ceil(span / 4)));
  context.beginPath();
  context.moveTo(x0, y);
  for (let s = 0; s <= steps; s++) {
    const t = s / steps;
    const x = x0 + span * t;
    const w = evalFadeCurve(isOut ? 1 - t : t, curveKind, exponent);
    context.lineTo(x, y + h * (1 - w));
  }
  context.lineTo(x1, y);
  context.closePath();
  context.fillStyle = palette.canvas;
  context.globalAlpha = 0.42;
  context.fill();

  context.beginPath();
  for (let s = 0; s <= steps; s++) {
    const t = s / steps;
    const x = x0 + span * t;
    const w = evalFadeCurve(isOut ? 1 - t : t, curveKind, exponent);
    const py = y + h * (1 - w);
    if (s === 0) context.moveTo(x, py);
    else context.lineTo(x, py);
  }
  context.globalAlpha = 0.92;
  context.strokeStyle = palette.clip_fade;
  context.lineWidth = 1.25;
  context.stroke();
  context.globalAlpha = 1;
}

function drawClips(wantPinned = null) {
  const {
    clips, clip_data: info, clip_labels: labels,
    clip_fades: fadesBuf, clip_fade_data: fadeFlagsBuf,
    media_segments: media, media_segment_data: mediaInfo,
  } = buffers;
  for (let idx = 0, i = 0, m = 0; i < clips.length; idx++, i += clips.stride, m += info.stride) {
    const trackIdx = info.data[m];
    if (wantPinned !== null && pinnedTrackIdSet.has(trackIdx) !== wantPinned) continue;
    const x0 = clips.data[i];
    const x1 = clips.data[i + 1];
    const y = clips.data[i + 2] + 3;
    const h = clips.data[i + 3] - 6;
    const span = x1 - x0;
    if (span < 1 || h <= 0) continue;
    const clip = info.data[m + 2];
    const accent = palette.curve_colors[(clip + 1) % palette.curve_colors.length];
    const dimmed = isTrackDimmed(trackIdx);
    context.save();
    if (dimmed) context.globalAlpha = 0.42;
    context.beginPath();
    context.roundRect(x0, y, span, h, 4);
    context.fillStyle = palette.group_row;
    context.fill();
    context.globalAlpha = dimmed ? 0.16 : 0.24;
    context.fillStyle = accent;
    context.fill();
    context.globalAlpha = dimmed ? 0.45 : 0.9;
    context.strokeStyle = accent;
    context.lineWidth = 1;
    context.stroke();
    context.clip();

    const start = info.data[m + 6];
    const end = start + info.data[m + 7];
    context.lineWidth = 1;
    context.strokeStyle = accent;
    context.globalAlpha = dimmed ? 0.35 : 0.6;
    context.beginPath();
    const center = y + h * 0.72;
    for (let j = start; j < end; j++) {
      const px = j * media.stride;
      const left = media.data[px];
      const right = media.data[px + 1];
      if (right <= left) continue;
      if (j !== start) {
        context.moveTo(left, y + 2);
        context.lineTo(left, y + h - 2);
      }
      const meta = j * mediaInfo.stride;
      const first = q64(mediaInfo.data, meta);
      const last = q64(mediaInfo.data, meta + 4);
      const phase = Number(first % sourcePeriod) / sourceUnitsPerSecond;
      const duration = Number(last - first) / sourceUnitsPerSecond;
      const count = Math.ceil((right - left) / 2);
      for (let sample = 0; sample < count; sample++) {
        const u = (sample + 0.5) / count;
        const t = phase + duration * u;
        const envelope = 0.16 + 0.84 * Math.abs(Math.sin(20 * Math.PI * t + clip));
        const signal = 0.55 * Math.sin(318 * Math.PI * t) + 0.45 * Math.cos(172 * Math.PI * t);
        const amplitude = h * 0.22 * envelope * (0.25 + 0.75 * Math.abs(signal));
        const x = left + (right - left) * u;
        context.moveTo(x, center - amplitude);
        context.lineTo(x, center + amplitude);
      }
    }
    context.stroke();

    const fi = idx * fadesBuf.stride;
    const fm = idx * fadeFlagsBuf.stride;
    const inFlags = fadeFlagsBuf.data[fm];
    const outFlags = fadeFlagsBuf.data[fm + 1];
    if (inFlags & 1) {
      drawFadeWedge(fadesBuf.data[fi], fadesBuf.data[fi + 1], y, h, false, (inFlags >>> 4) & 0xf, fadesBuf.data[fi + 3]);
    }
    if (outFlags & 1) {
      drawFadeWedge(fadesBuf.data[fi + 4], fadesBuf.data[fi + 5], y, h, true, (outFlags >>> 4) & 0xf, fadesBuf.data[fi + 7]);
    }

    context.globalAlpha = dimmed ? 0.55 : 1;
    const previous = i - clips.stride;
    const following = i + clips.stride;
    const labelLeft = previous >= 0 && clips.data[previous + 2] === clips.data[i + 2]
      ? Math.max(x0, clips.data[previous + 1]) : x0;
    const labelRight = following < clips.length && clips.data[following + 2] === clips.data[i + 2]
      ? Math.min(x1, clips.data[following]) : x1;
    const labelSpan = labelRight - labelLeft;
    if (labelSpan > 29) {
      const text = label(labels, info.data[m + 8], info.data[m + 9]);
      const pingPong = info.data[m + 4] === 2 && labelSpan > 135;
      context.fillStyle = palette.text;
      context.font = `600 11px ${sans}`;
      context.textBaseline = "middle";
      context.fillText(text, labelLeft + 7, y + 7.5, labelSpan - (pingPong ? 75 : 13));
      if (pingPong) {
        context.fillStyle = palette.loop_active;
        context.font = `9px ${mono}`;
        context.fillText("PING-PONG", labelRight - 62, y + 7.5, 57);
      }
    }
    context.restore();

    if (inFlags & 2) drawFadeHandle(fadesBuf.data[fi + 2], y + 3, false);
    if (outFlags & 2) drawFadeHandle(fadesBuf.data[fi + 6], y + 3, false);
  }

  const { crossfades: fades, crossfade_data: fadeInfo } = buffers;
  for (let i = 0, m = 0; i < fades.length; i += fades.stride, m += fadeInfo.stride) {
    if (wantPinned !== null && pinnedTrackIdSet.has(fadeInfo.data[m]) !== wantPinned) continue;
    const x0 = fades.data[i];
    const x1 = fades.data[i + 1];
    const y = fades.data[i + 2] + 3;
    const h = fades.data[i + 3] - 6;
    if (x1 <= x0 || h <= 0) continue;
    context.fillStyle = palette.canvas;
    context.globalAlpha = 0.58;
    context.fillRect(x0, y, x1 - x0, h);
    context.globalAlpha = 1;
    const top = y + 3;
    const bottom = y + h - 3;
    const smooth = fadeInfo.data[m + 4] === 1;
    const third = (x1 - x0) / 3;
    context.lineWidth = 1.25;
    context.strokeStyle = palette.crossfade;
    context.beginPath();
    context.moveTo(x0, bottom);
    if (smooth) context.bezierCurveTo(x0 + third, bottom, x1 - third, top, x1, top);
    else context.lineTo(x1, top);
    context.moveTo(x0, top);
    if (smooth) context.bezierCurveTo(x0 + third, top, x1 - third, bottom, x1, bottom);
    else context.lineTo(x1, bottom);
    context.stroke();
  }
}

function drawFadeHandle(x, y, highlighted) {
  const r = highlighted ? 4.2 : 3.2;
  context.fillStyle = highlighted ? palette.hover_accent : palette.clip_fade;
  context.strokeStyle = palette.canvas;
  context.lineWidth = 1;
  context.beginPath();
  context.moveTo(x, y - r);
  context.lineTo(x + r, y);
  context.lineTo(x, y + r);
  context.lineTo(x - r, y);
  context.closePath();
  context.fill();
  context.stroke();
}

function drawMarkers(wantPinned = null) {
  const { markers, marker_data: info, marker_labels: labels, rows, row_data: rowInfo } = buffers;
  const rowOffsets = new Map();
  for (let i = 0, r = 0; i < rows.length; i += rows.stride, r += rowInfo.stride) {
    rowOffsets.set(rowInfo.data[r], i);
  }
  for (let i = 0, m = 0; i < markers.length; i += markers.stride, m += info.stride) {
    if (wantPinned !== null && pinnedTrackIdSet.has(info.data[m]) !== wantPinned) continue;
    const row = rowOffsets.get(info.data[m]);
    if (row === undefined) continue;
    const rowTop = rows.data[row];
    const rowHeight = rows.data[row + 1];
    const center = rowTop + rowHeight * 0.5;
    const x0 = markers.data[i];
    const x1 = markers.data[i + 1];
    const color = resolveMarkerColor(info.data[m + 4]);
    const text = label(labels, info.data[m + 7], info.data[m + 8]);
    context.save();
    clipRect(0, rowTop, width, rowHeight);
    context.fillStyle = color;
    if (info.data[m + 6]) {
      const span = x1 - x0;
      const band = Math.min(16, rowHeight);
      const y = center - band * 0.5;
      context.globalAlpha = 0.2;
      context.fillRect(x0, y, span, band);
      context.globalAlpha = 1;
      context.fillRect(x0, y, span, 1.5);
      context.fillRect(x0, y, 2.5, band);
      context.fillRect(x1 - 2.5, y, 2.5, band);
      if (span >= 13) {
        context.fillStyle = palette.text;
        context.font = "11px " + sans;
        context.textBaseline = "middle";
        context.fillText(text, x0 + 6, center, span - 12);
      }
    } else {
      const flag = Math.min(13, rowHeight);
      const y = center - flag * 0.5;
      context.beginPath();
      context.moveTo(x0 - 4, y);
      context.lineTo(x0 + 4, y);
      context.lineTo(x0 + 4, y + flag * 0.6);
      context.lineTo(x0, y + flag);
      context.lineTo(x0 - 4, y + flag * 0.6);
      context.closePath();
      context.fill();
      const next = i + markers.stride;
      const labelEnd = next < markers.length && info.data[m + info.stride] === info.data[m]
        ? markers.data[next] - 6 : width;
      const labelWidth = labelEnd - x0 - 8;
      if (labelWidth > 23) {
        context.font = "11px " + sans;
        context.textBaseline = "middle";
        context.fillText(text, x0 + 8, center, labelWidth);
      }
    }
    context.restore();
  }
}

function tracePoints(buffer, start, count) {
  if (!count) return;
  let offset = start * buffer.stride;
  context.moveTo(buffer.data[offset], buffer.data[offset + 1]);
  const end = offset + count * buffer.stride;
  for (offset += buffer.stride; offset < end; offset += buffer.stride) {
    context.lineTo(buffer.data[offset], buffer.data[offset + 1]);
  }
}

function drawQuatDiscontinuities(top) {
  const { quat_discontinuities: xs, quat_discontinuity_data: data } = buffers;
  if (!xs.length) return;
  context.save();
  context.font = `700 9.5px ${mono}`;
  context.textBaseline = "middle";
  for (let i = 0, m = 0; i < xs.length; i += xs.stride, m += data.stride) {
    const x = xs.data[i];
    if (x < 0 || x > width) continue;
    const isWarn = data.data[m + 4] === 1;
    const color = isWarn ? (palette.quat_seam_warn ?? palette.playhead) : (palette.quat_seam_info ?? palette.snap);
    context.strokeStyle = color;
    context.globalAlpha = isWarn ? 0.65 : 0.4;
    context.setLineDash(guideDash);
    context.lineWidth = isWarn ? 1.5 : 1;
    strokeLine(x, top + 16, x, height);
    context.setLineDash(solid);
    context.globalAlpha = 0.95;
    context.fillStyle = palette.header;
    context.fillRect(x - 11, top + 3, 22, 13);
    context.strokeRect(x - 11, top + 3, 22, 13);
    context.fillStyle = color;
    context.fillText("±q", x - 6.5, top + 9.5);
  }
  context.restore();
}

function drawGraph(top) {
  const {
    m4_strips: strips, m4_points: points, curve_ranges: ranges,
    curve_key_lod_alpha: lod, curve_flags: cflags,
  } = buffers;
  rebuildCurveFlagsLookup();
  context.save();
  clipRect(0, top, width, height - top);
  const ticks = studio.value_axis_ticks(56);
  drawValueGrid(ticks);
  context.lineJoin = "round";
  context.lineCap = "round";
  for (let c = 0, r = 0; r < ranges.length; c++, r += ranges.stride) {
    const cf = c < cflags.length ? cflags.data[c] : 0;
    const pinned = (cf & 1) !== 0;
    const stripStart = ranges.data[r + 6];
    const stripEnd = stripStart + ranges.data[r + 7];
    for (let s = stripStart; s < stripEnd; s++) {
      const i = s * strips.stride;
      const trackIdx = strips.data[i];
      const dimmed = isTrackDimmed(trackIdx) || (cf & (2 | 4 | 8)) !== 0;
      const dim = dimmed ? 0.25 : 1;
      context.strokeStyle = trackColor(trackIdx);
      context.beginPath();
      tracePoints(points, strips.data[i + 2], strips.data[i + 3]);
      context.globalAlpha = 0.13 * dim;
      context.lineWidth = pinned ? 4.8 : 4;
      context.stroke();
      context.globalAlpha = (pinned ? 1 : 0.9) * dim;
      context.lineWidth = pinned ? 1.8 : 1.15;
      context.stroke();
    }
  }
  const spans = buffers.m4_spans;
  for (let c = 0, r = 0; r < ranges.length; c++, r += ranges.stride) {
    const trackIdx = ranges.data[r];
    const cf = c < cflags.length ? cflags.data[c] : 0;
    const dimmed = isTrackDimmed(trackIdx) || (cf & (2 | 4 | 8)) !== 0;
    context.globalAlpha = dimmed ? 0.18 : 0.65;
    context.fillStyle = trackColor(trackIdx);
    const start = ranges.data[r + 12] * spans.stride;
    const end = start + ranges.data[r + 13] * spans.stride;
    for (let j = start; j < end; j += spans.stride) {
      const p = spans.data;
      context.fillRect(p[j], p[j + 2], Math.max(1, p[j + 1] - p[j]), Math.max(1, p[j + 3] - p[j + 2]));
    }
  }
  drawCurveSegments(null);
  drawQuatDiscontinuities(top);
  context.globalAlpha = 1;
  drawValueLabels(ticks, top);
  const { graph_keys: keys, graph_key_ids: ids } = buffers;
  for (let curveIdx = 0, r = 0; r < ranges.length; curveIdx++, r += ranges.stride) {
    const alpha = curveIdx < lod.length ? lod.data[curveIdx] / 255 : 1;
    if (alpha <= 0.01) continue;
    const trackIdx = ranges.data[r];
    const cf = curveIdx < cflags.length ? cflags.data[curveIdx] : 0;
    const dim = isTrackDimmed(trackIdx) || (cf & (2 | 4 | 8)) !== 0;
    const keyAlpha = alpha * (dim ? 0.25 : 1);
    const kStart = ranges.data[r + 10];
    const kEnd = kStart + ranges.data[r + 11];
    for (let k = kStart; k < kEnd; k++) {
      const i = k * keys.stride;
      const m = k * ids.stride;
      drawKey(keys.data[i], keys.data[i + 1], 3.8, ids.data[m + 4], trackColor(ids.data[m]), ids.data[m + 5], keyAlpha);
    }
  }
  context.restore();
  context.fillStyle = palette.border;
  context.fillRect(0, top, width, 1);
}

function drawValueGrid(ticks) {
  context.lineWidth = 1;
  for (let i = 0; i < ticks.length; i += 4) {
    const y = Math.floor(ticks[i + 1]) + 0.5;
    context.strokeStyle = ticks[i + 3] ? palette.grid : palette.grid_minor;
    context.globalAlpha = ticks[i + 3] ? 0.55 : 0.35;
    strokeLine(0, y, width, y);
  }
  context.globalAlpha = 1;
}

function formatAxisValue(value, step) {
  if (!Number.isFinite(value)) return "--";
  if (value === 0) return "0";
  const exponent = Math.floor(Math.log10(Math.abs(value)));
  const stepExponent = step > 0 && Number.isFinite(step) ? Math.floor(Math.log10(step)) : exponent - 2;
  const decimals = Math.max(0, -stepExponent);
  if (decimals <= 9 && exponent + decimals <= 12 && exponent < 9) {
    const fixed = value.toFixed(decimals);
    return decimals ? fixed.replace(/0+$/, "").replace(/\.$/, "") : fixed;
  }
  return value.toExponential(Math.max(0, Math.min(16, exponent - stepExponent)));
}

function drawValueLabels(ticks, top) {
  context.textBaseline = "middle";
  context.font = "10px " + mono;
  const min = studio.graph_value_min();
  const max = studio.graph_value_max();
  const step = ticks.length >= 8 ? ticks[4] - ticks[0] : max - min;
  function drawLabel(value, y, zero, labelStep) {
    const text = formatAxisValue(value, labelStep);
    const metrics = context.measureText(text);
    const h = metrics.fontBoundingBoxAscent + metrics.fontBoundingBoxDescent + 2;
    const x = 5;
    const w = metrics.width + 8;
    const y0 = y - h * 0.5;
    if (x + w > width || y0 < top + 2 || y0 + h > height - 2) return false;
    context.fillStyle = palette.canvas;
    context.globalAlpha = 0.85;
    context.fillRect(x, y0, w, h);
    context.globalAlpha = 1;
    context.fillStyle = zero ? palette.text : palette.muted_text;
    context.fillText(text, 9, y);
    return true;
  }
  let drawn = false;
  for (let i = 0; i < ticks.length; i += 4) {
    drawn = drawLabel(ticks[i], ticks[i + 1], ticks[i + 3], step) || drawn;
  }
  if (!drawn) {
    const y = (top + height) * 0.5;
    const middle = min * 0.5 + max * 0.5;
    if (drawLabel(middle, y, middle === 0, step / 10)) {
      context.strokeStyle = palette.grid_minor;
      const text = formatAxisValue(middle, step / 10);
      strokeLine(13 + context.measureText(text).width, y, width, y);
    }
  }
}

function drawCurveSegments(selected) {
  const { curve_lines: lines, curve_data: info, polyline_points: polyline } = buffers;
  const count = selected ? selected.length : lines.length / lines.stride;
  const p = lines.data;
  let lastKey = "";
  context.lineJoin = "round";
  const seamTicks = [];
  for (let n = 0; n < count; n++) {
    const index = selected ? selected.data[n] : n;
    const m = index * info.stride;
    const i = index * lines.stride;
    const track = info.data[m];
    const metadata = info.data[m + 3];
    const startFlags = metadata & 0xff;
    const endFlags = (metadata >>> 8) & 0xff;
    const origin = (metadata >>> 16) & 0xff;
    const seriesKind = (metadata >>> 24) & 0xff;
    const extrap = (origin & 1) !== 0;
    const cf = curveSegmentFlagsMap.get(index) ?? 0;
    const pinned = (cf & 1) !== 0;
    const dimmed = !selected && (isTrackDimmed(track) || (cf & (2 | 4 | 8)) !== 0);
    const cap = ((startFlags | endFlags) & 0x18) || (origin & 8) ? "butt" : "round";
    const styleKey = `${track}:${seriesKind}:${cap}:${extrap ? 1 : 0}:${pinned ? 1 : 0}:${dimmed ? 1 : 0}`;
    if (styleKey !== lastKey) {
      if (lastKey) context.stroke();
      context.strokeStyle = selected ? palette.selection : resolveSeriesColor(track, seriesKind);
      const baseAlpha = selected ? 1 : (dimmed ? 0.22 : pinned ? 1 : 0.88);
      context.globalAlpha = extrap ? baseAlpha * 0.48 : baseAlpha;
      context.lineWidth = selected ? 2.4 : (pinned ? 2.2 : 1.6);
      context.lineCap = cap;
      context.setLineDash(extrap ? extrapDash : solid);
      context.beginPath();
      lastKey = styleKey;
    }
    const kind = info.data[m + 2];
    if (kind === 3) {
      tracePoints(polyline, info.data[m + 4], info.data[m + 5]);
    } else {
      context.moveTo(p[i], p[i + 1]);
      if (kind === 2) {
        context.bezierCurveTo(p[i + 2], p[i + 3], p[i + 4], p[i + 5], p[i + 6], p[i + 7]);
      } else {
        context.lineTo(p[i + 2], p[i + 3]);
        if (kind === 1) context.lineTo(p[i + 4], p[i + 5]);
      }
      if ((startFlags & 0x20) !== 0) seamTicks.push([p[i], p[i + 1]]);
      if ((endFlags & 0x20) !== 0) {
        const ex = kind === 2 ? p[i + 6] : kind === 1 ? p[i + 4] : p[i + 2];
        const ey = kind === 2 ? p[i + 7] : kind === 1 ? p[i + 5] : p[i + 3];
        seamTicks.push([ex, ey]);
      }
    }
  }
  if (lastKey) context.stroke();
  context.setLineDash(solid);
  if (seamTicks.length) {
    context.strokeStyle = palette.extrapolated_dash ?? palette.muted_text;
    context.globalAlpha = 0.65;
    context.lineWidth = 1.25;
    for (const [sx, sy] of seamTicks) strokeLine(sx, sy - 5, sx, sy + 5);
  }
  context.globalAlpha = 1;
}

function drawGhostCurves(graphTop) {
  const { ghost_curve_segments: segs, ghost_polyline_points: pts } = buffers;
  if (!segs.length || graphTop === undefined) return;
  const f32 = new Float32Array(segs.data.buffer, segs.data.byteOffset, segs.length);
  context.save();
  clipRect(0, graphTop, width, height - graphTop);
  context.strokeStyle = palette.ghost_curve ?? palette.muted_text;
  context.globalAlpha = 0.55;
  context.lineWidth = 1.4;
  context.setLineDash(ghostDash);
  context.beginPath();
  for (let i = 0; i < segs.length; i += segs.stride) {
    const kind = segs.data[i + 2];
    if (kind === 3) {
      tracePoints(pts, segs.data[i + 4], segs.data[i + 5]);
    } else {
      context.moveTo(f32[i + 6], f32[i + 7]);
      if (kind === 2) {
        context.bezierCurveTo(
          f32[i + 8], f32[i + 9], f32[i + 10], f32[i + 11], f32[i + 12], f32[i + 13],
        );
      } else {
        context.lineTo(f32[i + 8], f32[i + 9]);
        if (kind === 1) context.lineTo(f32[i + 10], f32[i + 11]);
      }
    }
  }
  context.stroke();
  context.setLineDash(solid);
  context.restore();
}

function drawControls() {
  const { dense_graph_keys: keys, dense_graph_key_ids: ids, tangent_handles: handles, tangent_data: info } = buffers;
  for (let i = 0, m = 0; i < handles.length; i += handles.stride, m += info.stride) {
    const x = handles.data[i + 2];
    const y = handles.data[i + 3];
    const flags = info.data[m + 5];
    const selected = (flags & 1) !== 0;
    const hovered = (flags & 2) !== 0;
    const weighted = (flags & 4) !== 0;
    const mode = (flags >>> 4) & 0xf;
    const modeColor = palette.tangent_colors[mode] ?? palette.muted_text;
    context.strokeStyle = hovered ? palette.hover_accent : selected ? palette.selection : modeColor;
    context.lineWidth = hovered || selected ? 1.5 : 1.1;
    context.setLineDash(weighted ? solid : tangentDash);
    strokeLine(handles.data[i], handles.data[i + 1], x, y);
    context.setLineDash(solid);
    context.fillStyle = weighted ? (selected ? palette.selection : modeColor) : palette.canvas;
    const r = hovered ? 4.3 : selected ? 3.8 : 3.1;
    context.beginPath();
    if (weighted) {
      context.rect(x - r * 0.85, y - r * 0.85, r * 1.7, r * 1.7);
    } else {
      context.arc(x, y, r, 0, Math.PI * 2);
    }
    context.fill();
    context.stroke();
  }
  highlightRecords(buffers.selected_dense_graph_keys, 3, (index, flags) => {
    const i = index * keys.stride;
    const m = index * ids.stride;
    drawKey(keys.data[i], keys.data[i + 1], flags & 1 ? 5.5 : 3.8, ids.data[m + 4], trackColor(ids.data[m]), ids.data[m + 5] | flags);
  });
}

function highlightRecords(selected, hoverSlot, draw) {
  const h = buffers.hover_target;
  let hovered = h.length >= 13 && h.data[6 + hoverSlot] !== HOVER_NONE ? h.data[6 + hoverSlot] : -1;
  for (let i = 0; i < selected.length; i++) {
    const index = selected.data[i];
    draw(index, index === hovered ? 3 : 1);
    if (index === hovered) hovered = -1;
  }
  if (hovered >= 0) draw(hovered, 2);
}

function drawDopesheetInteractionPass(wantPinned) {
  const {
    rows, row_data: rowInfo, keys_xy: keys, key_ids: ids, summary_keys: summaries, summary_data: summaryInfo,
    summary_selections: selected, clips, clip_data: clipInfo, clip_fades: fadesBuf, clip_fade_data: fadeFlagsBuf,
    markers, marker_data: markerInfo, hover_target: hover,
  } = buffers;
  const matchRow = (rowIdx) => {
    if (wantPinned === null) return true;
    const rm = rowIdx * rowInfo.stride;
    return rm < rowInfo.length && Boolean(rowInfo.data[rm + 4] & (1 << 11)) === wantPinned;
  };
  const matchTrack = (trackIdx) => wantPinned === null || pinnedTrackIdSet.has(trackIdx) === wantPinned;

  highlightRecords(buffers.selected_rows, 0, (index, flags) => {
    if (!matchRow(index)) return;
    const i = index * rows.stride;
    context.fillStyle = flags & 1 ? palette.selection_fill : palette.hover_row;
    context.globalAlpha = flags & 1 ? 1 : 0.45;
    context.fillRect(0, rows.data[i], width, rows.data[i + 1]);
    context.globalAlpha = 1;
  });
  for (let i = 0; i < selected.length; i += selected.stride) {
    const idx = selected.data[i];
    if (!matchTrack(summaryInfo.data[idx * summaryInfo.stride])) continue;
    const j = idx * summaries.stride;
    const selBits = selected.data[i + 1];
    if (selBits & 1) {
      drawKey(summaries.data[j], summaries.data[j + 1], 4.4, 1, palette.selection, 1);
    } else if (selBits & 2) {
      const sx = summaries.data[j];
      const sy = summaries.data[j + 1];
      context.save();
      context.strokeStyle = palette.selection;
      context.lineWidth = 1.6;
      context.beginPath();
      context.moveTo(sx, sy - 4.8);
      context.lineTo(sx + 4.8, sy);
      context.lineTo(sx, sy + 4.8);
      context.lineTo(sx - 4.8, sy);
      context.closePath();
      context.stroke();
      context.restore();
    }
  }
  highlightRecords(buffers.selected_dopesheet_keys, 1, (index, flags) => {
    const i = index * keys.stride;
    const m = index * ids.stride;
    if (!matchTrack(ids.data[m])) return;
    drawKey(keys.data[i], keys.data[i + 1], 6.4, ids.data[m + 6], trackColor(ids.data[m]), flags | ids.data[m + 7]);
  });
  context.lineWidth = 1.6;
  highlightRecords(buffers.selected_clips, 4, (index, flags) => {
    if (!matchTrack(clipInfo.data[index * clipInfo.stride])) return;
    const i = index * clips.stride;
    const p = clips.data;
    context.strokeStyle = flags & 2 && !(flags & 1) ? palette.hover_accent : palette.selection;
    context.beginPath();
    context.roundRect(p[i], p[i + 2] + 3, p[i + 1] - p[i], p[i + 3] - 6, 4);
    context.stroke();
  });
  if (hover.length >= 13 && hover.data[0] === 7 && hover.data[10] !== HOVER_NONE) {
    const clipIdx = hover.data[10];
    if (matchTrack(clipInfo.data[clipIdx * clipInfo.stride])) {
      const outgoing = hover.data[5] === 1;
      const ci = clipIdx * clips.stride;
      const fi = clipIdx * fadesBuf.stride;
      const fm = clipIdx * fadeFlagsBuf.stride;
      const flags = fadeFlagsBuf.data[fm + (outgoing ? 1 : 0)];
      if (flags & 2) {
        const hx = fadesBuf.data[fi + (outgoing ? 6 : 2)];
        drawFadeHandle(hx, clips.data[ci + 2] + 6, true);
      }
    }
  }
  highlightRecords(buffers.selected_markers, 5, (index, flags) => {
    const i = index * markers.stride;
    const p = markers.data;
    const row = markerInfo.data[index * markerInfo.stride];
    if (!matchTrack(row)) return;
    context.strokeStyle = flags & 2 && !(flags & 1) ? palette.hover_accent : palette.selection;
    for (let j = 0; j < rows.length; j += rows.stride) {
      if (rowInfo.data[j / rows.stride * rowInfo.stride] !== row) continue;
      const y = rows.data[j] + rows.data[j + 1] / 2;
      context.strokeRect(p[i] - 5, y - 9, p[i + 1] - p[i] + 10, 18);
      break;
    }
  });
  // MarkerEdge trim grip highlight (hover_target kind 10)
  if (hover.length >= 13 && hover.data[0] === 10 && hover.data[11] !== HOVER_NONE) {
    const mIdx = hover.data[11];
    const rowTrack = markerInfo.data[mIdx * markerInfo.stride];
    if (matchTrack(rowTrack)) {
      const isEnd = hover.data[5] === 1;
      const mx = markers.data[mIdx * markers.stride + (isEnd ? 1 : 0)];
      for (let j = 0; j < rows.length; j += rows.stride) {
        if (rowInfo.data[j / rows.stride * rowInfo.stride] !== rowTrack) continue;
        const cy = rows.data[j] + rows.data[j + 1] / 2;
        context.fillStyle = palette.hover_accent;
        context.fillRect(mx - 2, cy - 9, 4, 18);
        break;
      }
    }
  }
}

function drawInteraction(top, pinnedH = 0) {
  const bottom = studio.dopesheet_bottom_px();
  const graph = studio.graph_top_px();
  if (bottom !== undefined) {
    const scrollTop = Math.min(bottom, top + Math.max(0, pinnedH));
    if (pinnedH <= 0) {
      context.save();
      clipRect(0, top, width, bottom - top);
      drawDopesheetInteractionPass(null);
      context.restore();
    } else {
      if (bottom > scrollTop) {
        context.save();
        clipRect(0, scrollTop, width, bottom - scrollTop);
        drawDopesheetInteractionPass(false);
        context.restore();
      }
      if (scrollTop > top) {
        context.save();
        clipRect(0, top, width, scrollTop - top);
        drawDopesheetInteractionPass(true);
        context.restore();
      }
    }
  }
  if (graph !== undefined) {
    context.save();
    clipRect(0, graph, width, height - graph);
    drawCurveSegments(buffers.selected_curve_segments);
    drawControls();
    const { graph_keys: keys, graph_key_ids: ids } = buffers;
    highlightRecords(buffers.selected_graph_keys, 2, (index, flags) => {
      const i = index * keys.stride;
      const m = index * ids.stride;
      drawKey(keys.data[i], keys.data[i + 1], 5.5, ids.data[m + 4], trackColor(ids.data[m]), ids.data[m + 5] | flags);
    });
    context.restore();
  }
  interactionContext.drawImage(canvas, 0, 0);
}

function drawCagePane(data, offset, paneTop, paneBottom) {
  if (!data[offset] || paneTop === undefined || paneBottom === undefined) return;
  const [left, right, pivot] = data;
  const top = data[offset + 1];
  const bottom = data[offset + 2];
  context.save();
  clipRect(0, paneTop, width, paneBottom - paneTop);
  context.strokeStyle = palette.retime;
  context.lineWidth = 1.5;
  if (left === right || top === bottom) {
    strokeLine(left, top, right, bottom);
  } else {
    context.fillStyle = palette.retime;
    context.globalAlpha = 0.08;
    context.fillRect(left, top, right - left, bottom - top);
    context.globalAlpha = 1;
    context.strokeRect(left, top, right - left, bottom - top);
  }
  context.setLineDash(guideDash);
  context.strokeStyle = palette.retime;
  strokeLine(pivot, top, pivot, bottom);
  context.setLineDash(solid);
  context.fillStyle = palette.retime;
  context.strokeStyle = palette.canvas;
  context.lineWidth = 1;
  for (const x of [left, right]) {
    for (const y of [top, bottom]) {
      context.fillRect(x - 3, y - 3, 6, 6);
      context.strokeRect(x - 3, y - 3, 6, 6);
    }
  }
  context.restore();
}

function drawLoopRibbon(primaryTop) {
  const { loop_selection: loopSel, work_range: work, hover_target: hover } = buffers;
  const hoverKind = hover.length >= 13 ? hover.data[0] : 0;

  // Interactive WorkRange bar & draggable handles (hover codes 13 = WorkRangeEdge, 14 = WorkRangeBody)
  if (work.length >= 2) {
    const rawLeft = work.data[0];
    const rawRight = work.data[1];
    const wx0 = Math.max(0, rawLeft);
    const wx1 = Math.min(width, rawRight);
    if (wx1 > wx0) {
      const workBodyHot = hoverKind === 14;
      const workLeftHot = hoverKind === 13 && hover.data[5] === 0;
      const workRightHot = hoverKind === 13 && hover.data[5] === 1;
      context.save();
      context.fillStyle = palette.work_range;
      context.fillRect(wx0, 0, wx1 - wx0, primaryTop);
      // Top interactive WorkRange ribbon bar
      context.fillStyle = workBodyHot ? palette.hover_accent : palette.selection;
      context.globalAlpha = workBodyHot ? 0.34 : 0.18;
      context.fillRect(wx0, 0, wx1 - wx0, 8);
      context.globalAlpha = workBodyHot ? 0.95 : 0.6;
      context.fillRect(wx0, 6, wx1 - wx0, 2);
      for (const [x, hot] of [[rawLeft, workLeftHot], [rawRight, workRightHot]]) {
        if (x < -4 || x > width + 4) continue;
        context.globalAlpha = hot ? 1 : 0.85;
        context.fillStyle = hot ? palette.hover_accent : palette.selection;
        context.fillRect(x - 2.5, 0, 5, 8);
      }
      context.restore();
    }
  }

  if (loopSel.length < 3) return;
  const left = loopSel.data[0];
  const right = loopSel.data[1];
  const enabled = loopSel.data[2] >= 0.5;
  const span = right - left;
  if (span <= 0) return;
  const bodyHot = hoverKind === 9;
  const leftHot = hoverKind === 8 && hover.data[5] === 0;
  const rightHot = hoverKind === 8 && hover.data[5] === 1;
  const baseColor = enabled ? palette.loop_active : palette.loop_inactive;
  context.save();
  context.fillStyle = baseColor;
  context.globalAlpha = enabled ? (bodyHot ? 0.38 : 0.24) : (bodyHot ? 0.22 : 0.12);
  context.fillRect(left, 0, span, 8);
  context.globalAlpha = enabled ? 1 : 0.65;
  context.fillRect(left, 0, span, 2.5);
  for (const [x, hot] of [[left, leftHot], [right, rightHot]]) {
    context.fillStyle = hot ? palette.hover_accent : baseColor;
    context.fillRect(x - 2.5, 0, 5, 8);
  }
  context.restore();
}

function drawGhostKeys(rulerHeight, sheetBottom, graphTop, pinnedH = 0) {
  const { ghost_keys: ghosts, ghost_key_data: data } = buffers;
  if (!ghosts.length) return;
  const drawDiamond = (x, y, r) => {
    context.beginPath();
    context.moveTo(x, y - r);
    context.lineTo(x + r, y);
    context.lineTo(x, y + r);
    context.lineTo(x - r, y);
    context.closePath();
    context.globalAlpha = 0.24;
    context.fill();
    context.globalAlpha = 0.85;
    context.stroke();
  };
  const drawSheetPass = (wantPinned) => {
    context.strokeStyle = palette.ghost_key;
    context.fillStyle = palette.ghost_key;
    context.lineWidth = 1.25;
    for (let i = 0, m = 0; i < ghosts.length; i += ghosts.stride, m += data.stride) {
      const flags = data.data[m + 5];
      if (!(flags & 1)) continue;
      if (wantPinned !== null) {
        const hasRowIdx = (flags & 4) !== 0 && data.data[m + 4] !== HOVER_NONE;
        const isPinned = hasRowIdx
          ? pinnedRowIndexSet.has(data.data[m + 4])
          : pinnedTrackIdSet.has(data.data[m]);
        if (isPinned !== wantPinned) continue;
      }
      const sy = ghosts.data[i + 1];
      if (sy >= rulerHeight && sy <= sheetBottom) drawDiamond(ghosts.data[i], sy, 4.8);
    }
  };
  if (sheetBottom !== undefined) {
    const scrollTop = Math.min(sheetBottom, rulerHeight + Math.max(0, pinnedH));
    if (pinnedH <= 0) {
      context.save();
      clipRect(0, rulerHeight, width, sheetBottom - rulerHeight);
      drawSheetPass(null);
      context.restore();
    } else {
      if (sheetBottom > scrollTop) {
        context.save();
        clipRect(0, scrollTop, width, sheetBottom - scrollTop);
        drawSheetPass(false);
        context.restore();
      }
      if (scrollTop > rulerHeight) {
        context.save();
        clipRect(0, rulerHeight, width, scrollTop - rulerHeight);
        drawSheetPass(true);
        context.restore();
      }
    }
  }
  if (graphTop !== undefined) {
    context.save();
    clipRect(0, graphTop, width, height - graphTop);
    context.strokeStyle = palette.ghost_key;
    context.fillStyle = palette.ghost_key;
    context.lineWidth = 1.25;
    for (let i = 0, m = 0; i < ghosts.length; i += ghosts.stride, m += data.stride) {
      if (!(data.data[m + 5] & 2)) continue;
      const gy = ghosts.data[i + 2];
      if (gy >= graphTop && gy <= height) drawDiamond(ghosts.data[i], gy, 4.4);
    }
    context.restore();
  }
}

function drawOverlayRanges(rulerHeight) {
  const { overlay_ranges: ranges } = buffers;
  if (ranges.length < 6) return;
  // SubSequence dimmed outer context curtains
  if (ranges.data[0] >= 0.5) {
    const x0 = Math.max(0, Math.min(width, ranges.data[1]));
    const x1 = Math.max(0, Math.min(width, ranges.data[2]));
    context.save();
    context.fillStyle = palette.subseq_curtain ?? "rgba(10,12,16,0.5)";
    if (x0 > 0) context.fillRect(0, rulerHeight, x0, height - rulerHeight);
    if (x1 < width) context.fillRect(x1, rulerHeight, width - x1, height - rulerHeight);
    context.strokeStyle = palette.selection;
    context.globalAlpha = 0.55;
    context.setLineDash(guideDash);
    if (x0 > 0 && x0 < width) strokeLine(x0, rulerHeight, x0, height);
    if (x1 > 0 && x1 < width) strokeLine(x1, rulerHeight, x1, height);
    context.setLineDash(solid);
    context.restore();
  }
  // Slip / Trim / Roll available media handle rails
  if (ranges.data[3] >= 0.5) {
    const mx0 = ranges.data[4];
    const mx1 = ranges.data[5];
    context.save();
    context.strokeStyle = palette.clip_media_wall ?? palette.constraint_wall;
    context.lineWidth = 2;
    context.setLineDash(guideDash);
    strokeLine(mx0, rulerHeight, mx0, height);
    strokeLine(mx1, rulerHeight, mx1, height);
    context.setLineDash(solid);
    context.restore();
  }
}

function drawRippleGhostsPass(wantPinned) {
  const { ripple_ghosts: ghosts, ripple_ghost_data: rdata } = buffers;
  context.strokeStyle = palette.retime;
  context.fillStyle = palette.retime;
  context.lineWidth = 1.5;
  context.setLineDash(guideDash);
  for (let i = 0, m = 0; i < ghosts.length; i += ghosts.stride, m += rdata.stride) {
    if (wantPinned !== null) {
      const isPinned = pinnedRowIndexSet.has(rdata.data[m + 4]) || pinnedTrackIdSet.has(rdata.data[m]);
      if (isPinned !== wantPinned) continue;
    }
    const x0 = ghosts.data[i];
    const x1 = ghosts.data[i + 1];
    const y = ghosts.data[i + 2] + 4;
    const h = Math.max(4, ghosts.data[i + 3] - 8);
    context.globalAlpha = 0.16;
    context.fillRect(x0, y, x1 - x0, h);
    context.globalAlpha = 0.85;
    context.strokeRect(x0, y, x1 - x0, h);
  }
  context.setLineDash(solid);
  context.globalAlpha = 1;
}

function drawRippleGhosts(rulerHeight, sheetBottom, pinnedH = 0) {
  const { ripple_ghosts: ghosts } = buffers;
  if (!ghosts.length || sheetBottom === undefined) return;
  const scrollTop = Math.min(sheetBottom, rulerHeight + Math.max(0, pinnedH));
  if (pinnedH <= 0) {
    context.save();
    clipRect(0, rulerHeight, width, sheetBottom - rulerHeight);
    drawRippleGhostsPass(null);
    context.restore();
    return;
  }
  if (sheetBottom > scrollTop) {
    context.save();
    clipRect(0, scrollTop, width, sheetBottom - scrollTop);
    drawRippleGhostsPass(false);
    context.restore();
  }
  if (scrollTop > rulerHeight) {
    context.save();
    clipRect(0, rulerHeight, width, scrollTop - rulerHeight);
    drawRippleGhostsPass(true);
    context.restore();
  }
}

function drawRazorGuide() {
  const { razor_guide: rg, razor_guide_data: rgd } = buffers;
  if (rg.length < 3 || rgd.length < 7) return;
  const x = Math.floor(rg.data[0]) + 0.5;
  const yTop = rg.data[1];
  const yBottom = rg.data[2];
  const flags = rgd.data[2];
  const allowed = (flags & 1) !== 0;
  const color = allowed ? (palette.razor_line ?? palette.playhead) : (palette.razor_blocked ?? palette.constraint_wall);
  context.save();
  context.strokeStyle = color;
  context.lineWidth = allowed ? 1.8 : 2.0;
  context.setLineDash(allowed ? solid : guideDash);
  strokeLine(x, yTop, x, yBottom);
  context.setLineDash(solid);
  if (!allowed) {
    const cy = (yTop + yBottom) * 0.5;
    context.lineWidth = 2;
    strokeLine(x - 5, cy - 5, x + 5, cy + 5);
    strokeLine(x + 5, cy - 5, x - 5, cy + 5);
  }
  context.restore();
}

function formatDragFeedback() {
  const { drag_feedback: f, drag_feedback_data: d } = buffers;
  if (f.length < 6 || d.length < 11) return null;
  const kind = d.data[0];
  if (!kind) return null;
  const flags = d.data[1];
  const t0 = signedTick(d.data, 2);
  const t1 = signedTick(d.data, 4);
  const t2 = signedTick(d.data, 6);
  const t3 = signedTick(d.data, 8);
  const aux = d.data[10];
  const v0 = f.data[2];
  const v1 = f.data[3];
  let clamped = false;
  let text = "";
  switch (kind) {
    case 1:
      text = `Δt ${formatTickSeconds(t0, true)}` + ((flags & 1) ? `  Δv ${v0 >= 0 ? "+" : ""}${v0.toFixed(3)}` : "");
      break;
    case 2:
      text = `${flags & 1 ? "Out" : "In"} dt ${(v0 / ticksPerSecond).toFixed(3)}s  dv ${v1 >= 0 ? "+" : ""}${v1.toFixed(3)}`;
      break;
    case 3:
      text = `Scale Time ×${v0.toFixed(2)}`;
      break;
    case 4:
      text = `Scale Value ×${v1.toFixed(2)}`;
      break;
    case 5:
      text = `Skew Time ${formatTickSeconds(t0, true)}`;
      break;
    case 6:
      text = `Skew Value ${v0 >= 0 ? "+" : ""}${v0.toFixed(3)}`;
      break;
    case 7:
      text = `Breakdown ${Math.round(v0 * 100)}%`;
      break;
    case 8:
      text = `Marker Δt ${formatTickSeconds(t0, true)}`;
      break;
    case 9:
      text = `Marker Δt ${formatTickSeconds(t0, true)}  Dur ${formatTickSeconds(t1)}`;
      break;
    case 10: {
      const clipKinds = ["Move", "Trim In", "Trim Out", "Roll", "Slip", "Slide", "Ripple"];
      const actionLabel = clipKinds[aux] ?? "Clip";
      clamped = (flags & 3) !== 0;
      text = `${actionLabel} Δt ${formatTickSeconds(t0, true)}  Dur ${formatTickSeconds(t1)}`;
      if (flags & (1 << 4)) text += ` / ${formatTickSeconds(t2)}`;
      if (flags & (1 << 5)) text += `  In ${formatTickSeconds(t3)}`;
      if (clamped) text += "  [Limit]";
      break;
    }
    case 11: {
      const curveNames = ["Lin", "Smooth", "Bezier", `Exp ${v0.toFixed(1)}`];
      const curveLabel = curveNames[(flags >>> 4) & 0xf] ?? "Fade";
      text = `Fade ${flags & 1 ? "Out" : "In"} ${formatTickSeconds(t0)} (${curveLabel})`;
      break;
    }
    case 12:
      text = `Loop ${formatTickSeconds(t0)} – ${formatTickSeconds(t1)}`;
      break;
    case 13: {
      const sculptNames = ["Breakdown", "Neighbor", "Push/Pull", "Default"];
      text = `Sculpt ${sculptNames[aux] ?? ""} ${(v0 * 100).toFixed(0)}%`;
      break;
    }
    case 14:
      text = `Work ${formatTickSeconds(t0)} – ${formatTickSeconds(t1)}`;
      break;
    case 15:
      text = `Time Extend (${flags & 1 ? "Right" : "Left"}) Δt ${formatTickSeconds(t1, true)} @ ${formatTickSeconds(t0)}`;
      break;
    default:
      return null;
  }
  return { x: f.data[0], y: f.data[1], text, clamped };
}

function drawDragFeedbackPill() {
  const pill = formatDragFeedback();
  if (!pill) return;
  context.save();
  context.font = `600 11px ${mono}`;
  context.textBaseline = "middle";
  const padX = 8;
  const h = 22;
  const w = context.measureText(pill.text).width + padX * 2;
  const x = Math.max(8, Math.min(width - w - 8, pill.x + 14));
  const y = Math.max(8, Math.min(height - h - 8, pill.y - h - 10));
  context.beginPath();
  context.roundRect(x, y, w, h, 5);
  context.fillStyle = palette.header;
  context.globalAlpha = 0.94;
  context.fill();
  context.globalAlpha = 1;
  context.lineWidth = 1.25;
  context.strokeStyle = pill.clamped ? palette.constraint_wall : palette.selection;
  context.stroke();
  context.fillStyle = pill.clamped ? palette.constraint_wall : palette.text;
  context.fillText(pill.text, x + padX, y + h * 0.5);
  context.restore();
}

function drawOverlays(primaryTop, effTop, pinnedH = 0) {
  const {
    marquee_rect: marquee, snap_guides: guides, value_snap_guide: vguide,
    retime_cage: cage, hover_time: hoverTime,
  } = buffers;
  const sheetBottom = studio.dopesheet_bottom_px();
  const graphTop = studio.graph_top_px();

  drawOverlayRanges(effTop);
  drawLoopRibbon(primaryTop);
  drawGhostCurves(graphTop);
  drawRippleGhosts(effTop, sheetBottom, pinnedH);

  if (hoverTime.length >= 1) {
    const hx = Math.floor(hoverTime.data[0]) + 0.5;
    if (hx >= 0 && hx <= width) {
      context.save();
      context.strokeStyle = palette.muted_text;
      context.globalAlpha = 0.34;
      context.lineWidth = 1;
      strokeLine(hx, effTop, hx, height);
      context.globalAlpha = 0.7;
      strokeLine(hx, primaryTop - 6, hx, effTop);
      context.restore();
    }
  }

  drawRazorGuide();
  drawGhostKeys(effTop, sheetBottom, graphTop, pinnedH);

  if (cage.length) {
    drawCagePane(cage.data, 6, effTop, sheetBottom);
    drawCagePane(cage.data, 3, graphTop, height);
  }
  if (marquee.length) {
    const [x0, y0, x1, y1] = marquee.data;
    context.fillStyle = palette.marquee_fill;
    context.strokeStyle = palette.marquee_stroke;
    context.lineWidth = 1;
    context.fillRect(x0, y0, x1 - x0, y1 - y0);
    context.strokeRect(x0, y0, x1 - x0, y1 - y0);
  }
  if (guides.length) {
    context.strokeStyle = palette.snap;
    context.lineWidth = 1;
    context.setLineDash(guideDash);
    for (let i = 0; i < guides.length; i++) strokeLine(guides.data[i], effTop, guides.data[i], height);
    context.setLineDash(solid);
  }
  if (vguide.length >= 3 && graphTop !== undefined) {
    const vy = Math.floor(vguide.data[0]) + 0.5;
    if (vy >= graphTop && vy <= height) {
      context.save();
      context.strokeStyle = palette.value_snap;
      context.lineWidth = 1;
      context.setLineDash(guideDash);
      strokeLine(0, vy, width, vy);
      context.setLineDash(solid);
      const valText = formatAxisValue(vguide.data[1], 0.01);
      context.font = `600 10px ${mono}`;
      const tw = context.measureText(valText).width + 10;
      context.fillStyle = palette.header;
      context.fillRect(width - tw - 6, vy - 8, tw, 16);
      context.strokeStyle = palette.value_snap;
      context.strokeRect(width - tw - 6, vy - 8, tw, 16);
      context.fillStyle = palette.value_snap;
      context.textBaseline = "middle";
      context.fillText(valText, width - tw - 1, vy);
      context.restore();
    }
  }

  const x = studio.playhead_x_px();
  if (x >= 0 && x <= width) {
    context.strokeStyle = palette.playhead;
    context.lineWidth = 1.25;
    strokeLine(Math.floor(x) + 0.5, primaryTop - 8, Math.floor(x) + 0.5, height);
    context.fillStyle = palette.playhead;
    context.beginPath();
    context.moveTo(x - 5.5, primaryTop - 13);
    context.lineTo(x + 5.5, primaryTop - 13);
    context.lineTo(x + 5.5, primaryTop - 7);
    context.lineTo(x, primaryTop - 1);
    context.lineTo(x - 5.5, primaryTop - 7);
    context.closePath();
    context.fill();
  }

  drawDragFeedbackPill();
}

function drawStatic() {
  const primaryTop = studio.ruler_height_px();
  const secondaryH = studio.secondary_ruler_height_px();
  const effTop = primaryTop + secondaryH;
  const pinnedH = studio.pinned_rows_height_px();
  const sheetBottom = studio.dopesheet_bottom_px();
  const graphTop = studio.graph_top_px();
  context.setTransform(canvas.width / width, 0, 0, canvas.height / height, 0, 0);
  context.fillStyle = palette.canvas;
  context.fillRect(0, 0, width, height);
  if (sheetBottom !== undefined) drawRows(effTop, sheetBottom, pinnedH);
  drawRuler(primaryTop, secondaryH);
  if (sheetBottom !== undefined) drawSheet(effTop, sheetBottom, pinnedH);
  if (graphTop !== undefined) drawGraph(graphTop);
  staticContext.drawImage(canvas, 0, 0);
}

function updateRangeBars() {
  const tBar = element("time-bar");
  const tThumb = element("time-bar-thumb");
  const tWidth = tBar.clientWidth;
  if (tWidth > 20) {
    try {
      const g = JSON.parse(studio.time_bar_geometry_json(tWidth, 24, 6));
      tThumb.style.left = `${g.thumb_start_px}px`;
      tThumb.style.width = `${Math.max(12, g.thumb_end_px - g.thumb_start_px)}px`;
    } catch { /* viewport not ready */ }
  }
  const vBar = element("value-bar");
  const vThumb = element("value-bar-thumb");
  const hasGraph = studio.graph_top_px() !== undefined;
  vBar.hidden = !hasGraph;
  if (hasGraph) {
    const vHeight = vBar.clientHeight;
    if (vHeight > 20) {
      try {
        const g = JSON.parse(studio.value_bar_geometry_json(vHeight, 24, 6));
        vBar.dataset.interactive = String(g.interactive);
        // ValueRangeBar coordinates are bottom-up in [0..vHeight].
        const topPx = Math.max(0, vHeight - g.thumb_end_px);
        const hPx = Math.max(12, g.thumb_end_px - g.thumb_start_px);
        vThumb.style.top = `${topPx}px`;
        vThumb.style.height = `${hPx}px`;
      } catch { /* graph axis not ready */ }
    }
  }
}

function renderSnapshot() {
  const force = fullResyncRequired;
  let stats;
  try {
    if (force) for (const buf of bufferList) buf.length = 0;
    stats = mutate(() => force ? studio.rebuild_snapshot() : studio.update_snapshot());
    syncBuffers();
    const instance = studio.snapshot_instance_id();
    const fresh = force || instance !== lastInstanceId;
    const rows = studio.rows_revision();
    const content = studio.static_content_revision();
    const overlay = studio.overlay_revision();
    const interaction = studio.interaction_revision();
    const selection = studio.selection_revision();
    const playhead = studio.playhead_revision();
    if (fresh || rows !== lastRowsRev) rebuildTrackColors();
    if (fresh || rows !== lastRowsRev || selection !== lastSelectionRev) updateTracks(stats.rows);
    const dirtyMask = studio.dirty_layers_mask();
    const overlayDirty = overlay !== lastOverlayRev || (dirtyMask & (1 << 5)) !== 0;
    const staticChanged = fresh || content !== lastStaticRev;
    const interactionChanged = staticChanged || interaction !== lastInteractionRev;
    if (staticChanged) drawStatic();
    else if (interactionChanged || overlayDirty || playhead !== lastPlayheadRev) {
      context.resetTransform();
      context.drawImage(interactionChanged ? staticCanvas : interactionCanvas, 0, 0);
      context.setTransform(canvas.width / width, 0, 0, canvas.height / height, 0, 0);
    }
    if (interactionChanged) drawInteraction(studio.effective_ruler_height_px(), stats.pinned_rows_height_px);
    if (interactionChanged || overlayDirty || playhead !== lastPlayheadRev) {
      drawOverlays(studio.ruler_height_px(), studio.effective_ruler_height_px(), stats.pinned_rows_height_px);
    }
    if (staticChanged || fresh) updateRangeBars();
    lastInteractionRev = interaction;
    lastSelectionRev = selection;
    const seekRev = studio.playhead_seek_revision();
    const pausedJustNow = playing && !stats.is_playing;
    const seekChanged = lastSeekRev !== undefined && seekRev !== lastSeekRev;
    const fallbackNeedsRefresh = inspectorUsesFallbackTick && (seekChanged || pausedJustNow);
    lastSeekRev = seekRev;
    updateToolbar(stats, fresh || dirty || staticChanged);
    const panelsSig = `${instance}:${content}:${selection}:${stats.can_undo}:${stats.can_redo}`;
    if (fresh || panelsSig !== lastPanelsSignature || fallbackNeedsRefresh) {
      lastPanelsSignature = panelsSig;
      syncStudioPanels();
    }
    lastInstanceId = instance;
    lastStaticRev = content;
    lastRowsRev = rows;
    lastOverlayRev = overlay;
    lastPlayheadRev = playhead;
    fullResyncRequired = false;
    if (force) status();
    return { hint: stats.repaint_hint, afterMs: stats.repaint_after_ms };
  } catch (error) {
    fullResyncRequired = true;
    throw error;
  } finally {
    stats?.free();
  }
}

// --- Left Outliner Rendering (UTF-8 match highlight, Curve/Ruler Pin, Inline Rename) ---

function makeTrackRow() {
  const row = document.createElement("div");
  row.className = "track-row";
  row.setAttribute("role", "option");
  const accent = document.createElement("span");
  accent.className = "track-accent";
  const chevron = document.createElement("button");
  chevron.type = "button";
  chevron.className = "track-chevron";
  chevron.setAttribute("aria-label", "Toggle group");
  const icon = document.createElement("span");
  icon.className = "track-icon";
  icon.setAttribute("aria-hidden", "true");
  const name = document.createElement("span");
  name.className = "track-name";
  const mod = document.createElement("span");
  mod.className = "track-mod";
  mod.textContent = "fx";
  mod.title = "Active curve modifiers";
  mod.hidden = true;
  const rowPin = document.createElement("button");
  rowPin.type = "button";
  rowPin.className = "row-pin-btn";
  rowPin.textContent = "⊤";
  rowPin.title = "Pin track row to top";
  rowPin.setAttribute("aria-pressed", "false");
  const pin = document.createElement("button");
  pin.type = "button";
  pin.className = "pin-btn";
  pin.textContent = "P";
  pin.setAttribute("aria-pressed", "false");
  const flags = document.createElement("span");
  flags.className = "track-flags";
  for (const [code, lbl, title] of [["0", "M", "Mute (drag to paint)"], ["1", "S", "Solo (drag to paint)"], ["2", "L", "Lock (drag to paint)"]]) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "flag-btn";
    btn.dataset.flag = code;
    btn.textContent = lbl;
    btn.title = title;
    btn.setAttribute("aria-pressed", "false");
    flags.append(btn);
  }
  row.append(accent, chevron, icon, name, mod, rowPin, pin, flags);
  tracks.append(row);
  return row;
}

function renderHighlightedName(container, nameBytes, matchStart, matchEnd) {
  container.textContent = "";
  if (matchStart === HOVER_NONE || matchEnd <= matchStart || matchEnd > nameBytes.length) {
    container.textContent = decoder.decode(nameBytes);
    return;
  }
  const before = decoder.decode(nameBytes.subarray(0, matchStart));
  const hit = decoder.decode(nameBytes.subarray(matchStart, matchEnd));
  const after = decoder.decode(nameBytes.subarray(matchEnd));
  if (before) container.append(document.createTextNode(before));
  const mark = document.createElement("mark");
  mark.className = "match-hl";
  mark.textContent = hit;
  container.append(mark);
  if (after) container.append(document.createTextNode(after));
}

function updateTracks(count) {
  const { rows, row_data: info, track_names: names } = buffers;
  const top = studio.effective_ruler_height_px();
  const pinnedH = studio.pinned_rows_height_px();
  const bottom = studio.dopesheet_bottom_px() ?? height;
  tracks.style.maxHeight = `${Math.max(120, bottom - top)}px`;
  element("empty-tracks").hidden = count !== 0;
  const divider = element("pinned-rows-divider");
  if (divider) {
    divider.hidden = pinnedH <= 0;
    if (pinnedH > 0) divider.style.top = `${pinnedH}px`;
  }
  let selected = 0;
  for (let row = 0; row < count; row++) {
    const node = tracks.children[row] ?? makeTrackRow();
    const i = row * rows.stride;
    const m = row * info.stride;
    const index = info.data[m];
    const gen = info.data[m + 1];
    const kind = info.data[m + 3];
    const flags = info.data[m + 4];
    const collapsed = (flags & (1 << 1)) !== 0;
    const muted = (flags & (1 << 2)) !== 0;
    const solo = (flags & (1 << 3)) !== 0;
    const locked = (flags & (1 << 4)) !== 0;
    const inheritedMuted = (flags & (1 << 6)) !== 0;
    const soloDimmed = (flags & (1 << 7)) !== 0;
    const hasModifiers = (flags & (1 << 8)) !== 0;
    const curvePinned = (flags & (1 << 9)) !== 0;
    const rulerPinned = (flags & (1 << 10)) !== 0;
    const rowPinned = (flags & (1 << 11)) !== 0;
    const nameOffset = info.data[m + 6];
    const nameLen = info.data[m + 7];
    const matchStart = info.data[m + 8];
    const matchEnd = info.data[m + 9];
    const nameBytes = names.data.subarray(nameOffset, nameOffset + nameLen);
    const nameText = decoder.decode(nameBytes);
    const relTop = rows.data[i] - top;

    node.hidden = false;
    node.style.top = `${relTop}px`;
    node.style.height = `${rows.data[i + 1]}px`;
    // Clip scrollable unpinned rows cleanly below the sticky pinned band.
    node.style.clipPath = !rowPinned && pinnedH > 0 && relTop < pinnedH
      ? `inset(${Math.max(0, pinnedH - relTop)}px 0 0 0)`
      : "";
    node.style.setProperty("--depth", Math.min(8, info.data[m + 2]));
    node.style.setProperty("--track-color", trackColor(index));
    node.dataset.track = index;
    node.dataset.generation = gen;
    node.dataset.kind = kind;
    node.dataset.odd = Boolean(buffers.row_indices.data[row] % 2);
    node.dataset.dimmed = String(inheritedMuted || soloDimmed);
    node.dataset.pinned = String(rowPinned);

    const isSelected = selected < buffers.selected_rows.length && buffers.selected_rows.data[selected] === row;
    node.setAttribute("aria-selected", String(isSelected));
    if (isSelected) selected++;

    const chevron = node.children[1];
    chevron.hidden = kind !== 0;
    chevron.textContent = collapsed ? "▸" : "▾";

    const nameEl = node.children[3];
    const isRenaming = renameState && renameState.trackIdx === index && renameState.trackGen === gen;
    if (!isRenaming) {
      renderHighlightedName(nameEl, nameBytes, matchStart, matchEnd);
    }

    node.children[4].hidden = !hasModifiers;

    const rowPinBtn = node.children[5];
    rowPinBtn.setAttribute("aria-pressed", String(rowPinned));
    rowPinBtn.title = rowPinned ? "Unpin track row from top" : "Pin track row to top";

    const pinBtn = node.children[6];
    if (kind === 1 || kind === 2) {
      pinBtn.hidden = false;
      pinBtn.dataset.pinKind = "curve";
      pinBtn.textContent = "P";
      pinBtn.title = curvePinned ? "Unpin curve from Graph Editor" : "Pin curve in Graph Editor";
      pinBtn.setAttribute("aria-pressed", String(curvePinned));
    } else if (kind === 5) {
      pinBtn.hidden = false;
      pinBtn.dataset.pinKind = "ruler";
      pinBtn.textContent = "R";
      pinBtn.title = rulerPinned ? "Unpin marker track from Ruler" : "Pin marker track to Ruler Ribbon";
      pinBtn.setAttribute("aria-pressed", String(rulerPinned));
    } else {
      pinBtn.hidden = true;
    }

    const flagBtns = node.children[7].children;
    flagBtns[0].setAttribute("aria-pressed", String(muted));
    flagBtns[1].setAttribute("aria-pressed", String(solo));
    flagBtns[2].setAttribute("aria-pressed", String(locked));
    node.title = nameText;
  }
  for (let row = count; row < tracks.children.length && !tracks.children[row].hidden; row++) {
    tracks.children[row].hidden = true;
  }
}

function startInlineRename(trackIdx, trackGen) {
  const row = [...tracks.children].find(
    (el) => !el.hidden && Number(el.dataset.track) === trackIdx && Number(el.dataset.generation) === trackGen,
  );
  if (!row) {
    studio?.cancel_rename();
    return;
  }
  const outliner = JSON.parse(studio.outliner_json());
  let started = false;
  if (!perform(() => { started = studio.begin_rename(trackIdx, trackGen) === true; }) || !started) {
    return;
  }
  const fresh = JSON.parse(studio.outliner_json());
  if (!fresh.rename.active) return;
  renameState = { trackIdx, trackGen, stampToken: fresh.stamp_token || outliner.stamp_token };
  const nameEl = row.children[3];
  nameEl.textContent = "";
  const input = document.createElement("input");
  input.type = "text";
  input.className = "rename-input";
  input.value = fresh.rename.buffer;
  let settled = false;
  const commit = () => {
    if (settled) return;
    settled = true;
    const token = renameState?.stampToken;
    renameState = null;
    perform(() => studio.commit_rename(token, input.value));
    lastRowsRev = undefined;
  };
  const cancel = () => {
    if (settled) return;
    settled = true;
    renameState = null;
    studio.cancel_rename();
    lastRowsRev = undefined;
    requestRender();
  };
  input.addEventListener("keydown", (ev) => {
    ev.stopPropagation();
    if (ev.key === "Enter") { ev.preventDefault(); commit(); }
    else if (ev.key === "Escape") { ev.preventDefault(); cancel(); }
  });
  input.addEventListener("blur", commit);
  nameEl.append(input);
  input.focus();
  input.select();
}

// --- Toolbar, Breadcrumb, Inspector & History Panel Sync ---

function updateToolbar(stats, refresh) {
  if (refresh || playing !== stats.is_playing) {
    playing = stats.is_playing;
    element("play").setAttribute("aria-pressed", String(playing));
    element("play-label").textContent = playing ? "Pause" : "Play";
  }
  element("playhead").textContent = stats.playhead_readout;
  element("rebuild-time").textContent = `Rebuild: ${(stats.rebuild_us / 1000).toFixed(2)} ms`;
  if (!refresh) return;

  const tb = JSON.parse(studio.toolbar_state_json());
  element("loop").setAttribute("aria-pressed", String(tb.loop_enabled));
  element("retime").setAttribute("aria-pressed", String(tb.retime_cage_enabled));
  element("snap-toggle").setAttribute("aria-pressed", String(tb.snap_enabled));
  element("clip-warp-toggle").setAttribute("aria-pressed", String(tb.show_clip_warp_overlay));
  element("tool-mode").value = String(tb.tool_mode);
  element("follow-mode").value = String(tb.follow_mode);
  element("extrap-mode").value = String(tb.extrapolation_visibility);
  element("quat-mode").value = String(tb.quat_graph_mode);
  element("isolation-mode").value = String(tb.curve_isolation);
  element("y-axis-mode").value = String(tb.y_axis_mode);
  element("ripple-preview").value = String(tb.ripple_preview_mode);
  element("ruler-mode").value = String(tb.ruler_mode);
  element("secondary-ruler-mode").value = String(tb.secondary_ruler_mode);
  const autoKeyEl = element("auto-key-mode");
  autoKeyEl.value = String(tb.auto_key_mode);
  autoKeyEl.dataset.active = String(tb.auto_key_mode !== 0);
  element("retime-pivot-mode").value = String(tb.retime_pivot_mode);
  element("ghost-toggle").disabled = !tb.has_ghost_curves;
  element("ghost-toggle").setAttribute("aria-pressed", String(tb.has_ghost_curves && tb.ghost_curves_visible));
  element("ghost-clear").disabled = !tb.has_ghost_curves;
  element("undo").disabled = !stats.can_undo;
  element("redo").disabled = !stats.can_redo;
  element("simplify").disabled = !tb.can_process_selection;
  element("bake").disabled = !tb.can_process_selection;
  for (const btn of element("view-modes").querySelectorAll("button")) {
    btn.setAttribute("aria-pressed", String(Number(btn.dataset.mode) === tb.view_mode));
  }
  const modifierMode = studio.modifier_mode();
  element("modifiers").disabled = modifierMode === undefined;
  element("modifiers").value = modifierMode ?? 0;

  const keyCount = element("key-count");
  keyCount.textContent = `${integers.format(stats.max_track_keys)} keys`;
  keyCount.title = `Largest track. ${integers.format(stats.total_doc_keys)} keys in document.`;
  const m4 = element("m4-count");
  m4.hidden = !stats.m4_strips;
  m4.textContent = `${integers.format(buffers.m4_points.length / buffers.m4_points.stride)} M4 pts`;
}

function cancelTransientPanelDrags() {
  ActivePanelDrag.cancel();
}

const SLIDER_STEP_KEYS = new Set([
  "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End",
]);

function handleKeyboardSliderBlur(kind, target, event) {
  if (!ActivePanelDrag.matches(kind, target) || !ActivePanelDrag.active?.meta?.keyboard) return;
  // Window lost OS focus (e.g. Alt+Tab): never commit unconfirmed edits.
  if (!document.hasFocus()) {
    ActivePanelDrag.cancel();
    return;
  }
  // Intra-page focus transfer to another focusable control in this document: commit immediately.
  if (event.relatedTarget instanceof Node && document.contains(event.relatedTarget)) {
    ActivePanelDrag.commit();
    return;
  }
  // `relatedTarget === null`: could be a click on non-focusable page background OR a browser
  // firing element `blur` slightly before `window.blur` flips `document.hasFocus()`.
  const activeDrag = ActivePanelDrag.active;
  setTimeout(() => {
    if (ActivePanelDrag.active !== activeDrag) return;
    if (document.hasFocus()) ActivePanelDrag.commit();
    else ActivePanelDrag.cancel();
  }, 0);
}

function makeInspRow(labelText, valueText) {
  const row = document.createElement("div");
  row.className = "insp-row";
  const lbl = document.createElement("label");
  lbl.textContent = labelText;
  const val = document.createElement("span");
  val.className = "insp-val";
  val.textContent = valueText;
  row.append(lbl, val);
  return row;
}

function syncStudioPanels() {
  lastOutlinerStampToken = JSON.parse(studio.outliner_json()).stamp_token;
  renderBreadcrumb();
  renderInspector();
  renderHistory();
}

function renderBreadcrumb() {
  const bc = JSON.parse(studio.breadcrumb_json());
  const bar = element("breadcrumb-bar");
  const list = element("breadcrumb-list");
  bar.hidden = !bc.is_nested;
  list.textContent = "";
  if (!bc.is_nested) return;
  for (let i = 0; i < bc.items.length; i++) {
    const item = bc.items[i];
    const li = document.createElement("li");
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "breadcrumb-item";
    btn.textContent = item.label;
    if (i === bc.items.length - 1) {
      btn.setAttribute("aria-current", "page");
    } else {
      btn.addEventListener("click", () => {
        cancelTransientPanelDrags();
        perform(() => {
          studio.pop_to_depth(item.depth);
          fullResyncRequired = true;
        });
      });
    }
    li.append(btn);
    list.append(li);
  }
}

function rgbFloatToHex(r, g, b) {
  const c = (v) => Math.max(0, Math.min(255, Math.round(v * 255))).toString(16).padStart(2, "0");
  return `#${c(r)}${c(g)}${c(b)}`;
}

function hexToRgbFloats(hex) {
  const n = parseInt(hex.slice(1), 16);
  return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
}

function renderInspector() {
  const container = element("inspector-body");
  if (ActivePanelDrag.isKind("compoundSlider") || ActivePanelDrag.isKind("colorPicker")) {
    return; // Don't rebuild DOM sliders mid-drag!
  }
  const focusedEl = document.activeElement;
  const restoreSliderKey = focusedEl && container.contains(focusedEl)
    && focusedEl.dataset.compoundSliderKey
    ? focusedEl.dataset.compoundSliderKey
    : null;
  const data = JSON.parse(studio.inspector_json());
  lastInspectorStampToken = data.stamp_token;
  inspectorUsesFallbackTick = Boolean(data.compound?.uses_fallback_tick);
  inspectorRenderedTick = studio.playhead_tick();
  container.textContent = "";

  // 1. Compound Channel Group card (RGBA Color Picker / Vec3 / Euler)
  if (data.compound) {
    const cmp = data.compound;
    const card = document.createElement("section");
    card.className = "insp-card";
    const hdr = document.createElement("h3");
    hdr.textContent = cmp.kind_label;
    if (cmp.is_color_rgba && cmp.authored_values.some((v) => v > 1.0)) {
      const pill = document.createElement("span");
      pill.className = "hdr-pill";
      pill.textContent = "HDR";
      hdr.append(pill);
    }
    card.append(hdr);

    const vals = [...cmp.authored_values];
    const freshStampToken = () => {
      try {
        const fresh = JSON.parse(studio.inspector_json());
        lastInspectorStampToken = fresh.stamp_token;
        return fresh.stamp_token;
      } catch {
        return data.stamp_token;
      }
    };
    const refreshAfterCompound = () => {
      lastPanelsSignature = "";
      requestRender();
    };

    if (cmp.is_color_rgba && vals.length === 4) {
      const swatchRow = document.createElement("div");
      swatchRow.className = "color-swatch-row";
      const picker = document.createElement("input");
      picker.type = "color";
      picker.value = rgbFloatToHex(vals[0], vals[1], vals[2]);
      const hexLabel = document.createElement("span");
      hexLabel.className = "insp-val";
      hexLabel.textContent = picker.value.toUpperCase();
      let lastCommittedRgb = [vals[0], vals[1], vals[2]];
      let lastCommittedHex = picker.value;
      picker.addEventListener("input", () => {
        if (!ActivePanelDrag.matches("colorPicker", picker)) {
          if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
          if (inspectorUsesFallbackTick && studio.playhead_tick() !== inspectorRenderedTick) {
            renderInspector();
            return;
          }
          let began = false;
          const stamp = freshStampToken();
          if (perform(() => {
            began = studio.begin_compound_edit(stamp, cmp.group_index, cmp.group_gen) === true;
          }) && began) {
            const startRgb = [...lastCommittedRgb];
            const startHex = lastCommittedHex;
            ActivePanelDrag.begin({
              kind: "colorPicker",
              target: picker,
              pointerId: null,
              onCommit: () => {
                lastCommittedRgb = [vals[0], vals[1], vals[2]];
                lastCommittedHex = picker.value;
                perform(() => studio.commit_compound_edit());
                refreshAfterCompound();
              },
              onCancel: () => {
                vals[0] = startRgb[0];
                vals[1] = startRgb[1];
                vals[2] = startRgb[2];
                picker.value = startHex;
                hexLabel.textContent = startHex.toUpperCase();
                perform(() => studio.cancel_compound_edit());
                refreshAfterCompound();
              },
            });
          } else {
            picker.value = lastCommittedHex;
            hexLabel.textContent = lastCommittedHex.toUpperCase();
            return;
          }
        }
        const [r, g, b] = hexToRgbFloats(picker.value);
        vals[0] = r; vals[1] = g; vals[2] = b;
        hexLabel.textContent = picker.value.toUpperCase();
        if (!perform(() => studio.update_compound_edit(new Float64Array(vals), 0b0111))) {
          ActivePanelDrag.cancel();
        }
      });
      picker.addEventListener("cancel", () => {
        if (ActivePanelDrag.matches("colorPicker", picker)) {
          ActivePanelDrag.cancel();
        }
      });
      picker.addEventListener("change", () => {
        if (ActivePanelDrag.matches("colorPicker", picker)) {
          ActivePanelDrag.commit();
        } else {
          if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
          const [r, g, b] = hexToRgbFloats(picker.value);
          vals[0] = r; vals[1] = g; vals[2] = b;
          lastCommittedRgb = [r, g, b];
          lastCommittedHex = picker.value;
          hexLabel.textContent = picker.value.toUpperCase();
          const stamp = freshStampToken();
          perform(() => studio.apply_inspector_compound(
            stamp, cmp.group_index, cmp.group_gen, new Float64Array(vals), 0b0111,
          ));
        }
      });
      swatchRow.append(picker, hexLabel);
      card.append(swatchRow);
    }

    const chNames = cmp.is_color_rgba ? ["R", "G", "B", "A"] : cmp.track_names;
    let sliderToRefocus = null;
    for (let i = 0; i < vals.length; i++) {
      const row = document.createElement("div");
      row.className = "channel-slider";
      const lbl = document.createElement("label");
      lbl.textContent = chNames[i] || `Ch ${i}`;
      const slider = document.createElement("input");
      slider.type = "range";
      slider.min = cmp.is_color_rgba ? "0" : cmp.is_euler ? "-360" : "-2";
      slider.max = cmp.is_color_rgba ? (i < 3 ? "2" : "1") : cmp.is_euler ? "360" : "2";
      slider.step = cmp.is_euler ? "1" : "0.01";
      slider.value = String(vals[i]);
      const sliderKey = `${cmp.group_index}:${cmp.group_gen}:${i}`;
      slider.dataset.compoundSliderKey = sliderKey;
      if (restoreSliderKey === sliderKey) sliderToRefocus = slider;
      const out = document.createElement("output");
      out.textContent = vals[i].toFixed(2);
      const maskBit = 1 << i;
      let lastAppliedValue = vals[i];
      let suppressedPointerGesture = false;

      const restoreSliderDom = () => {
        vals[i] = lastAppliedValue;
        slider.value = String(lastAppliedValue);
        out.textContent = lastAppliedValue.toFixed(2);
      };

      const beginCompoundDrag = (pointerId, keyboard = false) => {
        suppressedPointerGesture = false;
        if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
        if (inspectorUsesFallbackTick && studio.playhead_tick() !== inspectorRenderedTick) {
          renderInspector();
          return false;
        }
        let began = false;
        const stamp = freshStampToken();
        if (perform(() => {
          began = studio.begin_compound_edit(stamp, cmp.group_index, cmp.group_gen) === true;
        }) && began) {
          const startValue = lastAppliedValue;
          ActivePanelDrag.begin({
            kind: "compoundSlider",
            target: slider,
            pointerId,
            meta: { keyboard },
            onCommit: () => {
              lastAppliedValue = vals[i];
              perform(() => studio.commit_compound_edit());
              refreshAfterCompound();
            },
            onCancel: () => {
              lastAppliedValue = startValue;
              restoreSliderDom();
              if (!keyboard) {
                suppressedPointerGesture = true;
                const clearSuppressed = () => {
                  setTimeout(() => { suppressedPointerGesture = false; }, 0);
                };
                window.addEventListener("pointerup", clearSuppressed, { once: true, capture: true });
                window.addEventListener("pointercancel", clearSuppressed, { once: true, capture: true });
              }
              perform(() => studio.cancel_compound_edit());
              refreshAfterCompound();
            },
          });
          return true;
        }
        return false;
      };

      slider.addEventListener("pointerdown", (ev) => {
        if (ev.button !== 0) return;
        if (!beginCompoundDrag(ev.pointerId, false)) {
          ev.preventDefault();
          restoreSliderDom();
        }
      });
      slider.addEventListener("keydown", (ev) => {
        if (ev.code === "Escape") {
          if (ActivePanelDrag.matches("compoundSlider", slider)) {
            ActivePanelDrag.handleEscape(ev);
          }
          return;
        }
        if (ev.code === "Enter") {
          if (ActivePanelDrag.matches("compoundSlider", slider)) {
            ev.preventDefault();
            ev.stopPropagation();
            ActivePanelDrag.commit();
          }
          return;
        }
        if (SLIDER_STEP_KEYS.has(ev.code)) {
          ev.stopPropagation();
          if (!ActivePanelDrag.matches("compoundSlider", slider)) {
            if (!beginCompoundDrag(null, true)) {
              ev.preventDefault();
              restoreSliderDom();
            }
          }
        }
      });
      slider.addEventListener("input", () => {
        if (suppressedPointerGesture) {
          restoreSliderDom();
          return;
        }
        const nextVal = Number(slider.value);
        vals[i] = nextVal;
        out.textContent = nextVal.toFixed(2);
        if (ActivePanelDrag.matches("compoundSlider", slider)) {
          if (!perform(() => studio.update_compound_edit(new Float64Array(vals), maskBit))) {
            ActivePanelDrag.cancel();
          }
        } else if (nextVal !== lastAppliedValue) {
          if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
          lastAppliedValue = nextVal;
          const stamp = freshStampToken();
          perform(() => studio.apply_inspector_compound(
            stamp, cmp.group_index, cmp.group_gen, new Float64Array(vals), maskBit,
          ));
        }
      });
      slider.addEventListener("blur", (ev) => {
        handleKeyboardSliderBlur("compoundSlider", slider, ev);
      });
      slider.addEventListener("change", () => {
        if (suppressedPointerGesture) {
          suppressedPointerGesture = false;
          restoreSliderDom();
          return;
        }
        if (ActivePanelDrag.matches("compoundSlider", slider)) {
          if (!ActivePanelDrag.active?.meta?.keyboard) {
            ActivePanelDrag.commit();
          }
          return;
        }
        const nextVal = Number(slider.value);
        if (nextVal !== lastAppliedValue) {
          if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
          vals[i] = nextVal;
          out.textContent = nextVal.toFixed(2);
          lastAppliedValue = nextVal;
          const stamp = freshStampToken();
          perform(() => studio.apply_inspector_compound(
            stamp, cmp.group_index, cmp.group_gen, new Float64Array(vals), maskBit,
          ));
        }
      });
      row.append(lbl, slider, out);
      card.append(row);
    }

    if (cmp.is_euler) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.textContent = "Run Coupled Euler Filter";
      btn.addEventListener("click", () => perform(() => studio.euler_filter(
        data.stamp_token, cmp.group_index, cmp.group_gen, true,
      )));
      card.append(btn);
    }
    container.append(card);
    if (sliderToRefocus) {
      sliderToRefocus.focus({ preventScroll: true });
    }
  }

  // 2. Selection card (Keys / Clips / Markers / Tracks)
  const sel = data.selection;
  const selCard = document.createElement("section");
  selCard.className = "insp-card";
  const sh = document.createElement("h3");
  sh.textContent = `Selection: ${sel.kind}`;
  selCard.append(sh);

  if (sel.kind === "keys") {
    selCard.append(makeInspRow("Count", `${sel.count} (${sel.editable_count} editable)`));
    if (sel.tick.state === "uniform") selCard.append(makeInspRow("Time", sel.tick.formatted));
    else if (sel.tick.state === "mixed") selCard.append(makeInspRow("Time", "Mixed"));
    if (sel.value.state === "uniform") selCard.append(makeInspRow("Value", sel.value.value.toFixed(4)));

    // KeyframeType selector
    const ktRow = document.createElement("div");
    ktRow.className = "insp-row";
    const ktLbl = document.createElement("label");
    ktLbl.textContent = "Key Type";
    const ktSel = document.createElement("select");
    for (const [val, text] of [[0, "Keyframe"], [1, "Breakdown"], [2, "Extreme"], [3, "Jitter"], [4, "MovingHold"]]) {
      const opt = document.createElement("option");
      opt.value = String(val);
      opt.textContent = text;
      ktSel.append(opt);
    }
    if (sel.key_type.state === "uniform") ktSel.value = String(sel.key_type.value);
    ktSel.addEventListener("change", () => perform(() => studio.set_key_type(data.stamp_token, Number(ktSel.value))));
    ktRow.append(ktLbl, ktSel);
    selCard.append(ktRow);

    if (sel.curve_key_count > 0) {
      // Interpolation + Tangent Mode + Handle ops
      const iRow = document.createElement("div");
      iRow.className = "insp-row";
      const iLbl = document.createElement("label");
      iLbl.textContent = "Interp";
      const iSel = document.createElement("select");
      for (const [v, t] of [[0, "Constant"], [1, "Linear"], [2, "CubicBezier"]]) {
        const o = document.createElement("option");
        o.value = String(v);
        o.textContent = t;
        iSel.append(o);
      }
      if (sel.interpolation.state === "uniform" && sel.interpolation.value <= 2) {
        iSel.value = String(sel.interpolation.value);
      }
      iSel.addEventListener("change", () => perform(() => studio.tangent_op(data.stamp_token, 5, Number(iSel.value), 0)));
      iRow.append(iLbl, iSel);
      selCard.append(iRow);

      const tRow = document.createElement("div");
      tRow.className = "insp-row";
      const tLbl = document.createElement("label");
      tLbl.textContent = "Tangent";
      const tSel = document.createElement("select");
      for (const [v, t] of [[0, "AutoClamped"], [1, "Auto"], [2, "Vector"], [3, "Aligned"], [4, "Free"]]) {
        const o = document.createElement("option");
        o.value = String(v);
        o.textContent = t;
        tSel.append(o);
      }
      if (sel.tangent_mode.state === "uniform") tSel.value = String(sel.tangent_mode.value);
      tSel.addEventListener("change", () => perform(() => studio.tangent_op(data.stamp_token, 4, Number(tSel.value), 0)));
      tRow.append(tLbl, tSel);
      selCard.append(tRow);

      const ops = document.createElement("div");
      ops.className = "insp-grid";
      const mkBtn = (text, fn) => {
        const b = document.createElement("button");
        b.type = "button";
        b.textContent = text;
        b.addEventListener("click", () => perform(fn));
        return b;
      };
      const isWeighted = sel.weighted.state === "uniform" && sel.weighted.value;
      ops.append(
        mkBtn("Break", () => studio.tangent_op(data.stamp_token, 0, 0, 0)),
        mkBtn("Unify", () => studio.tangent_op(data.stamp_token, 1, 0, 0)),
        mkBtn("Flatten", () => studio.tangent_op(data.stamp_token, 2, 0, 0)),
        mkBtn(isWeighted ? "Unweight" : "Weight", () => studio.tangent_op(data.stamp_token, 3, isWeighted ? 0 : 1, 0)),
      );
      selCard.append(ops);
    }
  } else if (sel.kind === "clips") {
    selCard.append(makeInspRow("Clips", String(sel.count)));
    if (sel.start.state === "uniform") selCard.append(makeInspRow("Start", sel.start.formatted));
    if (sel.duration.state === "uniform") selCard.append(makeInspRow("Duration", sel.duration.formatted));
    if (sel.source_in.state === "uniform") selCard.append(makeInspRow("Source In", sel.source_in.formatted));
    if (sel.primary_clip_index !== undefined && !sel.has_curve_warp) {
      const wb = document.createElement("button");
      wb.type = "button";
      wb.textContent = "Enable TimeWarp Curve";
      wb.addEventListener("click", () => perform(() => studio.enable_clip_warp_curve(
        data.stamp_token, sel.primary_clip_index, sel.primary_clip_gen,
      )));
      selCard.append(wb);
    }
    if (sel.is_subsequence && sel.primary_track_index !== undefined) {
      const db = document.createElement("button");
      db.type = "button";
      db.textContent = "Drill Into Sub-Sequence →";
      db.addEventListener("click", () => {
        cancelTransientPanelDrags();
        perform(() => {
          studio.drill_into_clip(sel.primary_track_index, sel.primary_track_gen, sel.primary_clip_index, sel.primary_clip_gen);
          fullResyncRequired = true;
        });
      });
      selCard.append(db);
    }
  } else if (sel.kind === "markers") {
    selCard.append(makeInspRow("Marker", sel.label ?? `${sel.count} selected`));
    if (sel.duration.state === "uniform") {
      selCard.append(makeInspRow("Duration", sel.duration.formatted));
    }
    const sw = document.createElement("div");
    sw.className = "palette-swatches";
    const mPal = palette.marker_palette ?? palette.curve_colors;
    for (let c = 0; c < mPal.length; c++) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "swatch-btn";
      btn.style.background = mPal[c];
      btn.title = `Marker color ${c + 1}`;
      btn.addEventListener("click", () => perform(() => studio.set_marker_properties(
        data.stamp_token,
        data.selection_token,
        sel.primary_marker_index,
        sel.primary_marker_gen,
        "",
        c + 1,
      )));
      sw.append(btn);
    }
    selCard.append(sw);
  } else if (sel.kind === "tracks" && data.primary_track) {
    selCard.append(makeInspRow("Track", data.primary_track.name));
    const renameBtn = document.createElement("button");
    renameBtn.type = "button";
    renameBtn.textContent = "Rename Track (F2)";
    renameBtn.addEventListener("click", () => startInlineRename(data.primary_track.index, data.primary_track.gen));
    selCard.append(renameBtn);
  } else {
    const empty = document.createElement("p");
    empty.className = "empty-tracks";
    empty.style.margin = "2px 0";
    empty.textContent = "Select a track, key, clip, or marker to inspect.";
    selCard.append(empty);
  }
  container.append(selCard);

  // 3. Discrete Enum / Bool card (S5 P2-10: disable on 0 keys, show "— Mixed —" placeholder on mixed values)
  if (data.discrete) {
    const disc = data.discrete;
    const dCard = document.createElement("section");
    dCard.className = "insp-card";
    const dh = document.createElement("h3");
    dh.textContent = disc.kind === 1 ? "Discrete Bool" : disc.kind === 2 ? "Discrete Enum" : "Discrete Track";
    dCard.append(dh);
    if (disc.entries.length) {
      const selEl = document.createElement("select");
      const hasDiscreteKeys = sel.kind === "keys" && sel.is_discrete && sel.count > 0;
      const payloadState = hasDiscreteKeys ? sel.discrete_payload?.state : "empty";
      if (!hasDiscreteKeys || payloadState === "mixed") {
        const placeholder = document.createElement("option");
        placeholder.value = "";
        placeholder.disabled = true;
        placeholder.selected = true;
        placeholder.textContent = payloadState === "mixed" ? "— Mixed —" : "— Select a key —";
        selEl.append(placeholder);
      }
      for (const e of disc.entries) {
        const opt = document.createElement("option");
        opt.value = e.payload;
        opt.textContent = e.label;
        selEl.append(opt);
      }
      if (hasDiscreteKeys && payloadState === "uniform") {
        selEl.value = sel.discrete_payload.value;
      }
      selEl.disabled = !hasDiscreteKeys || sel.editable_count === 0;
      selEl.addEventListener("change", () => {
        if (!selEl.value) return;
        perform(() => studio.set_discrete_payload(
          data.stamp_token,
          data.selection_token,
          disc.track_index,
          disc.track_gen,
          selEl.value,
        ));
      });
      dCard.append(selEl);
    }
    container.append(dCard);
  }

  // 4. Quaternion ±q Fixup card
  if (data.quat) {
    const q = data.quat;
    const qCard = document.createElement("section");
    qCard.className = "insp-card";
    const qh = document.createElement("h3");
    qh.textContent = "Quaternion Track";
    qCard.append(qh);
    if (q.has_cubic_hermite_opposite_hemisphere) {
      const warn = document.createElement("div");
      warn.className = "warn-banner";
      warn.textContent =
        `${q.discontinuity_count} opposite-hemisphere (±q) seam(s) affect CubicHermite interpolation. ` +
        "Aligning hemispheres modifies the CubicHermite trajectory (Undoable), unlike lossless Slerp/Squad alignment.";
      qCard.append(warn);
    } else if (q.discontinuity_count > 0) {
      const warn = document.createElement("div");
      warn.className = "warn-banner";
      warn.textContent = `${q.discontinuity_count} opposite-hemisphere (±q) seam(s) detected (lossless Slerp/Squad sign fixup).`;
      qCard.append(warn);
    }
    const alignBtn = document.createElement("button");
    alignBtn.type = "button";
    alignBtn.textContent = q.has_cubic_hermite_opposite_hemisphere
      ? "Align Hemispheres (Changes CubicHermite Path · Undoable)"
      : "Align Quaternion Hemispheres";
    alignBtn.addEventListener("click", () => perform(() => studio.align_quat_hemispheres(
      data.stamp_token, q.track_index, q.track_gen,
    )));
    qCard.append(alignBtn);
    container.append(qCard);
  }
}

function renderHistory() {
  const hist = JSON.parse(studio.history_json(64));
  element("history-count").textContent = String(Math.max(0, hist.total_entries - 1));
  const container = element("history-body");
  container.textContent = "";
  const list = document.createElement("div");
  list.className = "history-list";
  for (const entry of hist.entries) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "history-entry";
    btn.dataset.current = String(entry.is_current);
    btn.dataset.redo = String(entry.is_redo);
    btn.textContent = `${entry.index}. ${entry.label}`;
    btn.addEventListener("click", () => {
      if (!hist.jump_stamp_token) return;
      cancelTransientPanelDrags();
      perform(() => studio.jump_history(hist.jump_stamp_token, entry.index));
    });
    list.append(btn);
  }
  container.append(list);
}

// --- Floating Context Menu ---

function closeContextMenu() {
  const menu = element("context-menu");
  menu.hidden = true;
  menu.textContent = "";
  contextMenuStamp = null;
  studio?.close_context_menu();
}

function buildMenuDom(entries, container) {
  for (const item of entries) {
    if (item.type === "separator") {
      const sep = document.createElement("div");
      sep.className = "ctx-sep";
      container.append(sep);
    } else if (item.type === "submenu") {
      const wrap = document.createElement("div");
      wrap.className = "ctx-submenu";
      const trig = document.createElement("button");
      trig.type = "button";
      trig.className = "ctx-submenu-trigger";
      const lblSpan = document.createElement("span");
      lblSpan.textContent = item.label;
      const arrowSpan = document.createElement("span");
      arrowSpan.textContent = "▸";
      trig.append(lblSpan, arrowSpan);
      const sub = document.createElement("div");
      sub.className = "ctx-submenu-list";
      buildMenuDom(item.entries, sub);
      wrap.append(trig, sub);
      const positionSubmenu = () => {
        sub.classList.remove("flip-left", "flip-up");
        const wrapRect = wrap.getBoundingClientRect();
        const subRect = sub.getBoundingClientRect();
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        if (wrapRect.right + subRect.width > vw - 6 && wrapRect.left > vw - wrapRect.right) {
          sub.classList.add("flip-left");
        }
        if (wrapRect.top + subRect.height > vh - 6 && wrapRect.bottom > vh - wrapRect.top) {
          sub.classList.add("flip-up");
        }
      };
      wrap.addEventListener("mouseenter", positionSubmenu);
      wrap.addEventListener("focusin", positionSubmenu);
      container.append(wrap);
    } else if (item.type === "action") {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "ctx-item";
      btn.disabled = !item.enabled;
      const left = document.createElement("span");
      left.textContent = `${item.checked ? "✓ " : ""}${item.label}`;
      btn.append(left);
      if (item.shortcut) {
        const sc = document.createElement("span");
        sc.className = "ctx-shortcut";
        sc.textContent = item.shortcut;
        btn.append(sc);
      }
      btn.addEventListener("click", () => {
        const stamp = contextMenuStamp;
        if (!stamp) {
          closeContextMenu();
          return;
        }
        let resultJson;
        let ok = false;
        try {
          ok = perform(() => {
            resultJson = studio.execute_context_action(stamp, item.action_id, 0);
          });
        } finally {
          closeContextMenu();
        }
        if (ok && resultJson) {
          const res = JSON.parse(resultJson);
          if (res.kind === "begin_rename") startInlineRename(res.track_index, res.track_gen);
          else if (res.kind === "drill_into_clip") {
            cancelTransientPanelDrags();
            fullResyncRequired = true;
            requestRender();
          }
        }
      });
      container.append(btn);
    }
  }
}

function openContextMenu(clientX, clientY, localX, localY) {
  let menuJson;
  try {
    menuJson = studio.context_menu_json(localX, localY);
  } catch (err) {
    status(err);
    return;
  }
  const model = JSON.parse(menuJson);
  if (!model.entries.length) return;
  contextMenuStamp = model.stamp_token;
  const menu = element("context-menu");
  menu.textContent = "";
  buildMenuDom(model.entries, menu);
  menu.hidden = false;
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const rect = menu.getBoundingClientRect();
  menu.style.left = `${Math.max(6, Math.min(vw - rect.width - 6, clientX))}px`;
  menu.style.top = `${Math.max(6, Math.min(vh - rect.height - 6, clientY))}px`;
}

// --- Focus Ring Highlighting ---

function syncFocusRegionState(regionCode, focusTarget = false) {
  activeStudioRegion = REGION_NAMES[regionCode] ?? "canvas";
  for (const el of document.querySelectorAll("[data-region]")) {
    const active = Number(el.dataset.region) === regionCode;
    el.dataset.focused = String(active);
    if (active && focusTarget) el.focus({ preventScroll: true });
  }
}

function applyFocusRegion(regionCode) {
  syncFocusRegionState(regionCode, true);
}

// --- Core Loop & Idle 0 Hz rAF Scheduler ---

function status(error) {
  const node = element("status");
  node.hidden = !error;
  node.textContent = error ? error.message ?? String(error) : "";
}

function mutate(action, pointerId) {
  try {
    return action();
  } finally {
    const effect = studio.capture_effect_code();
    if (effect === 1 && pointerId !== undefined && studio.captured_button_code() >= 0) {
      try {
        canvas.setPointerCapture(pointerId);
        pointer = pointerId;
        capturedMask = studio.captured_button_code() === 0 ? 1 : 4;
      } catch (error) {
        studio.cancel_interaction();
        throw error;
      }
    } else if (effect === 2 && pointer !== null) {
      const released = pointer;
      pointer = null;
      capturedMask = 0;
      if (canvas.hasPointerCapture(released)) canvas.releasePointerCapture(released);
      canvas.style.cursor = studio.cursor();
    }
  }
}

function requestRender() {
  dirty = true;
  if (delayTimerId !== null) {
    clearTimeout(delayTimerId);
    delayTimerId = null;
  }
  if (rafId === null) {
    rafId = requestAnimationFrame(frame);
  }
}

let consecutiveRenderErrors = 0;

function scheduleFromHint(hintCode, afterMs) {
  const retryAllowed = fullResyncRequired && consecutiveRenderErrors < 2;
  if (dirty || retryAllowed || hintCode === 1) {
    if (delayTimerId !== null) {
      clearTimeout(delayTimerId);
      delayTimerId = null;
    }
    if (rafId === null) rafId = requestAnimationFrame(frame);
    return;
  }
  if (hintCode === 2) {
    if (delayTimerId === null) {
      delayTimerId = setTimeout(() => {
        delayTimerId = null;
        if (rafId === null) rafId = requestAnimationFrame(frame);
      }, Math.max(1, afterMs));
    }
    return;
  }
  lastFrame = 0;
  fpsStart = 0;
  fpsFrames = 0;
  element("fps").textContent = "Idle (0 Hz)";
}

function perform(action, pointerId) {
  consecutiveRenderErrors = 0;
  try {
    mutate(action, pointerId);
    status();
    return true;
  } catch (error) {
    status(error);
    return false;
  } finally {
    requestRender();
  }
}

function resize() {
  const bounds = canvas.getBoundingClientRect();
  if (bounds.width <= 0 || bounds.height <= 0) return;
  if (bounds.width === width && bounds.height === height && dpr === window.devicePixelRatio) return;
  width = bounds.width;
  height = bounds.height;
  dpr = window.devicePixelRatio;
  canvas.width = Math.max(1, Math.round(width * dpr));
  canvas.height = Math.max(1, Math.round(height * dpr));
  staticCanvas.width = canvas.width;
  staticCanvas.height = canvas.height;
  interactionCanvas.width = canvas.width;
  interactionCanvas.height = canvas.height;
  lastStaticRev = undefined;
  mutate(() => studio.resize(width, height));
  requestRender();
}

function frame(now) {
  rafId = null;
  let hintCode = 0;
  let afterMs = 0;
  try {
    if (dpr !== window.devicePixelRatio) resize();
    const preHint = studio.repaint_hint_code();
    const maxDt = preHint === 2 ? 1.0 : 0.1;
    const dt = lastFrame ? Math.min(Math.max(0, (now - lastFrame) / 1000), maxDt) : 0;
    let frameNeedsRedraw = false;
    if (preHint !== 0 && dt > 0) {
      const outcome = mutate(() => studio.advance_frame(dt));
      try {
        frameNeedsRedraw = outcome.needs_redraw;
        hintCode = outcome.repaint_hint;
        afterMs = outcome.repaint_after_ms;
      } finally {
        outcome.free();
      }
    }
    if (dirty || frameNeedsRedraw || fullResyncRequired) {
      if (pointer === null && lastPointer && dirty) sampleHover(lastPointer);
      const rendered = renderSnapshot();
      dirty = false;
      consecutiveRenderErrors = 0;
      if (rendered.hint === 1 || hintCode === 1) {
        hintCode = 1;
        afterMs = 0;
      } else if (rendered.hint === 2 && hintCode === 0) {
        hintCode = 2;
        afterMs = rendered.afterMs;
      }
    } else if (preHint !== 0) {
      hintCode = studio.repaint_hint_code();
      afterMs = studio.repaint_after_ms();
    }
  } catch (error) {
    dirty = false;
    playing = false;
    hintCode = 0;
    consecutiveRenderErrors += 1;
    status(error);
  }
  if (hintCode === 1 || hintCode === 2) lastFrame = now;
  if (hintCode === 1) {
    if (!fpsStart) fpsStart = now;
    fpsFrames++;
    if (now - fpsStart >= 500) {
      element("fps").textContent = `${Math.round(fpsFrames * 1000 / (now - fpsStart))} FPS`;
      fpsStart = now;
      fpsFrames = 0;
    }
  }
  scheduleFromHint(hintCode, afterMs);
}

function control(event) { return event.ctrlKey || event.metaKey; }
function wheelFactor(event) { return event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? height : 1; }
function wheelGranularity(event) { return event.deltaMode === 1 ? 1 : event.deltaMode === 2 ? 2 : 0; }

function rememberPointer(event) {
  lastPointer = {
    clientX: event.clientX, clientY: event.clientY,
    shift: event.shiftKey, ctrl: control(event), alt: event.altKey,
  };
  return lastPointer;
}

function canvasPoint(sample) {
  const rect = canvas.getBoundingClientRect();
  return [sample.clientX - rect.left, sample.clientY - rect.top];
}

function sampleHover(sample) {
  const [x, y] = canvasPoint(sample);
  if (x < 0 || x >= width || y < 0 || y >= height) {
    clearCanvasHover();
    return false;
  }
  const changed = mutate(() => studio.pointer_move(x, y, sample.shift, sample.ctrl, sample.alt));
  canvas.style.cursor = studio.cursor();
  return changed;
}

function finishPointer(sample) {
  const [x, y] = canvasPoint(sample);
  const button = studio.captured_button_code();
  perform(() => studio.pointer_up(x, y, button, sample.shift, sample.ctrl, sample.alt));
  canvas.style.cursor = studio.cursor();
}

// 1. Clear Canvas hover only — NEVER cancels ActivePanelDrag, compound edits, or curve sculpts.
function clearCanvasHover() {
  lastPointer = null;
  try {
    if (mutate(() => studio.clear_hover())) requestRender();
    canvas.style.cursor = "default";
  } catch (error) {
    status(error);
  }
}

// 2. Cancel an active Canvas pointer capture/drag (ONLY when Canvas owns capture).
function cancelCanvasDrag() {
  lastPointer = null;
  if (pointer === null && studio.captured_button_code() < 0) {
    clearCanvasHover();
    return;
  }
  try {
    if (mutate(() => studio.cancel_interaction())) requestRender();
    canvas.style.cursor = "default";
  } catch (error) {
    status(error);
  }
}

function bindCanvas() {
  canvas.addEventListener("contextmenu", (event) => {
    event.preventDefault();
    ActivePanelDrag.settlePrior("auto");
    const [x, y] = canvasPoint(event);
    openContextMenu(event.clientX, event.clientY, x, y);
  });
  window.addEventListener("pointerdown", (event) => {
    if (!event.target.closest?.("#context-menu")) closeContextMenu();
    const regionEl = event.target?.closest?.("[data-region]");
    if (!regionEl) return;
    const code = Number(regionEl.dataset.region);
    if (Number.isInteger(code) && code !== 3) {
      studio?.set_focus_region(code);
      syncFocusRegionState(code, false);
    }
  });
  canvas.addEventListener("pointerdown", (event) => {
    if (pointer !== null || (event.button !== 0 && event.button !== 1)) return;
    event.preventDefault();
    ActivePanelDrag.settlePrior("auto");
    studio.set_focus_region(3);
    applyFocusRegion(3);
    const sample = rememberPointer(event);
    const [x, y] = canvasPoint(sample);
    perform(() => {
      studio.pointer_down(x, y, event.button, sample.shift, sample.ctrl, sample.alt);
      canvas.style.cursor = studio.cursor();
    }, event.pointerId);
  });
  canvas.addEventListener("dblclick", (event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    ActivePanelDrag.settlePrior("auto");
    const sample = rememberPointer(event);
    const [x, y] = canvasPoint(sample);
    perform(() => {
      studio.pointer_double_click(x, y, event.button, sample.shift, sample.ctrl, sample.alt);
      canvas.style.cursor = studio.cursor();
    });
  });
  canvas.addEventListener("pointermove", (event) => {
    if (pointer !== null && pointer !== event.pointerId) return;
    const sample = rememberPointer(event);
    if (pointer === event.pointerId && (event.buttons & capturedMask) === 0) {
      finishPointer(sample);
      return;
    }
    try {
      if (pointer === null) {
        if (sampleHover(sample)) requestRender();
      } else {
        const [x, y] = canvasPoint(sample);
        if (mutate(() => studio.pointer_move(x, y, sample.shift, sample.ctrl, sample.alt))
            || studio.repaint_hint_code() !== 0) {
          requestRender();
        }
        canvas.style.cursor = studio.cursor();
      }
    } catch (error) {
      if (pointer !== null) cancelCanvasDrag();
      else clearCanvasHover();
      status(error);
    }
  });
  canvas.addEventListener("pointerup", (event) => {
    if (pointer === event.pointerId && (event.buttons & capturedMask) === 0) {
      finishPointer(rememberPointer(event));
    }
  });
  canvas.addEventListener("pointerleave", () => {
    if (pointer === null) clearCanvasHover();
  });
  for (const type of ["pointercancel", "lostpointercapture"]) {
    canvas.addEventListener(type, (event) => {
      if (pointer === event.pointerId) cancelCanvasDrag();
    });
  }
  canvas.addEventListener("wheel", (event) => {
    event.preventDefault();
    const sample = rememberPointer(event);
    const [x, y] = canvasPoint(sample);
    const factor = wheelFactor(event);
    const granularity = wheelGranularity(event);
    perform(() => studio.pointer_wheel(
      x, y,
      event.deltaX * factor, event.deltaY * factor,
      sample.shift, sample.ctrl, sample.alt,
      granularity,
    ));
  }, { passive: false });
  document.addEventListener("focusin", (event) => {
    const regionEl = event.target?.closest?.("[data-region]");
    if (!regionEl) return;
    const code = Number(regionEl.dataset.region);
    if (!Number.isInteger(code)) return;
    studio?.set_focus_region(code);
    syncFocusRegionState(code, false);
  });
  window.addEventListener("blur", () => {
    if (pointer !== null || studio.captured_button_code() >= 0) cancelCanvasDrag();
    else clearCanvasHover();
    // Native OS color dialogs can blur the window while open; settle them on cancel/change/window focus.
    if (!ActivePanelDrag.isKind("colorPicker")) {
      cancelTransientPanelDrags();
    }
  });
  window.addEventListener("focus", () => {
    if (!ActivePanelDrag.isKind("colorPicker")) return;
    const activeDrag = ActivePanelDrag.active;
    // Defer one macrotask so a legitimate `change` or `cancel` event from the OS color dialog fires first.
    setTimeout(() => {
      if (ActivePanelDrag.active === activeDrag) {
        ActivePanelDrag.settlePrior("auto");
      }
    }, 0);
  });
  window.addEventListener("keydown", (event) => {
    const inText = Boolean(event.target.matches?.("input, textarea, [contenteditable]"));
    const menuOpen = !element("context-menu").hidden;
    if (event.code === "Escape") {
      if (menuOpen) {
        event.preventDefault();
        event.stopPropagation();
        closeContextMenu();
        return;
      }
      if (ActivePanelDrag.handleEscape(event)) {
        return;
      }
    }
    // Canonical StudioFocusRing Tab / Shift+Tab traversal without hijacking text inputs!
    if (event.code === "Tab" && !event.ctrlKey && !event.metaKey && !event.altKey) {
      const nextRegion = studio.focus_tab(event.shiftKey, inText, menuOpen);
      if (nextRegion >= 0) {
        event.preventDefault();
        applyFocusRegion(nextRegion);
      }
      return;
    }
    // F2 triggers Outliner inline rename on primary selected track
    if (event.code === "F2" && !inText && !menuOpen) {
      const insp = JSON.parse(studio.inspector_json());
      if (insp.primary_track) {
        event.preventDefault();
        startInlineRename(insp.primary_track.index, insp.primary_track.gen);
        return;
      }
    }
    const activeGesture = pointer !== null;
    if (event.code !== "Escape" || !activeGesture) {
      if (inText || event.target.matches?.("select")) return;
      if (event.target.matches?.("button, a, [role='button'], [role='menuitem']")) return;
      const activeEl = document.activeElement;
      const targetEl = event.target;
      const insideNonCanvasRegion = Boolean(
        activeEl?.closest?.("#outliner-panel, #inspector-panel, #toolbar, #breadcrumb-bar")
        || targetEl?.closest?.("#outliner-panel, #inspector-panel, #toolbar, #breadcrumb-bar"),
      );
      const canvasOwnsFocus = activeStudioRegion === "canvas"
        && !insideNonCanvasRegion
        && (activeEl === canvas || activeEl === document.body || activeEl === document.documentElement || activeEl === null);
      if (!canvasOwnsFocus) return;
    }
    if (event.repeat && !studio.key_allows_repeat(event.code)) return;
    try {
      if (mutate(() => studio.key_down(event.code, event.shiftKey, control(event), event.altKey))) {
        event.preventDefault();
        requestRender();
        status();
      }
    } catch (error) {
      event.preventDefault();
      requestRender();
      status(error);
    }
  });
}

function bindRangeBars() {
  const tBar = element("time-bar");
  tBar.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
    const rect = tBar.getBoundingClientRect();
    let started = false;
    if (perform(() => { started = studio.time_bar_pointer_down(rect.width, 24, 6, e.clientX - rect.left) === true; }) && started) {
      ActivePanelDrag.begin({
        kind: "timeBar",
        target: tBar,
        pointerId: e.pointerId,
        onCommit: () => {
          studio.time_bar_pointer_up();
          updateRangeBars();
        },
        onCancel: () => {
          perform(() => studio.time_bar_cancel());
          updateRangeBars();
        },
      });
    }
  });
  tBar.addEventListener("pointermove", (e) => {
    if (!ActivePanelDrag.matches("timeBar", tBar, e.pointerId)) return;
    const rect = tBar.getBoundingClientRect();
    perform(() => studio.time_bar_pointer_move(e.clientX - rect.left));
  });
  tBar.addEventListener("dblclick", () => {
    ActivePanelDrag.cancel();
    perform(() => studio.time_bar_double_click());
  });

  const vBar = element("value-bar");
  vBar.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
    const rect = vBar.getBoundingClientRect();
    let started = false;
    // Bottom-up pixel coordinate
    if (perform(() => { started = studio.value_bar_pointer_down(rect.height, 24, 6, rect.bottom - e.clientY) === true; }) && started) {
      ActivePanelDrag.begin({
        kind: "valueBar",
        target: vBar,
        pointerId: e.pointerId,
        onCommit: () => {
          studio.value_bar_pointer_up();
          updateRangeBars();
        },
        onCancel: () => {
          perform(() => studio.value_bar_cancel());
          updateRangeBars();
        },
      });
    }
  });
  vBar.addEventListener("pointermove", (e) => {
    if (!ActivePanelDrag.matches("valueBar", vBar, e.pointerId)) return;
    const rect = vBar.getBoundingClientRect();
    perform(() => studio.value_bar_pointer_move(rect.bottom - e.clientY));
  });
  vBar.addEventListener("dblclick", () => {
    ActivePanelDrag.cancel();
    perform(() => studio.value_bar_double_click());
  });
}

function syncFilterChipsDom() {
  for (const c of element("filter-chips").querySelectorAll("[data-kind]")) {
    const b = Number(c.dataset.kind);
    c.setAttribute("aria-pressed", String(b === 0 ? chipKindMask === 0 : (chipKindMask & b) !== 0));
  }
  element("chip-modifiers").setAttribute("aria-pressed", String(chipModifiersOnly));
  const lockChip = element("chip-locked");
  lockChip.textContent = chipLockedFilter === 1 ? "Locked" : chipLockedFilter === 0 ? "Unlocked" : "Lock:Any";
  lockChip.dataset.locked = String(chipLockedFilter);
  lockChip.setAttribute("aria-pressed", String(chipLockedFilter !== -1));
}

function syncTimebase() {
  const tps = studio.ticks_per_second();
  ticksPerSecond = Number(tps);
  sourcePeriod = tps << 64n;
  sourceUnitsPerSecond = Number(sourcePeriod);
}

function applyOutlinerFilters() {
  ActivePanelDrag.settlePrior("auto");
  const query = element("track-search").value;
  const act = element("track-filter").value;
  perform(() => studio.set_filter_chips(
    chipKindMask,
    chipModifiersOnly,
    chipLockedFilter,
    query,
    act === "animated" || act === "both",
    act === "selected" || act === "both",
  ));
}

function bindControls() {
  const actions = {
    play: () => studio.toggle_play(),
    stop: () => studio.stop_playback(),
    loop: () => studio.apply_toolbar_action(10, 0),
    retime: () => studio.apply_toolbar_action(11, 0),
    "snap-toggle": () => studio.apply_toolbar_action(1, 0),
    "clip-warp-toggle": () => studio.apply_toolbar_action(8, 0),
    "ghost-capture": () => studio.apply_toolbar_action(5, 0),
    "ghost-toggle": () => studio.apply_toolbar_action(6, 0),
    "ghost-clear": () => studio.apply_toolbar_action(7, 0),
    "euler-filter": () => studio.euler_filter(lastInspectorStampToken, undefined, undefined, true),
    "breadcrumb-pop": () => { cancelTransientPanelDrags(); studio.pop_subsequence(); fullResyncRequired = true; },
    undo: () => { cancelTransientPanelDrags(); studio.undo(); },
    redo: () => { cancelTransientPanelDrags(); studio.redo(); },
    fit: () => studio.fit_all(),
    simplify: () => studio.simplify_selected_track(0.01),
    bake: () => studio.bake_selected_track(),
  };
  const explicitCancelActions = new Set(["undo", "redo", "breadcrumb-pop"]);
  for (const [id, action] of Object.entries(actions)) {
    element(id).addEventListener("click", () => {
      if (!explicitCancelActions.has(id)) ActivePanelDrag.settlePrior("auto");
      perform(action);
    });
  }

  const performToolbar = (fn) => {
    ActivePanelDrag.settlePrior("auto");
    perform(fn);
  };
  element("theme-preset").addEventListener("change", (e) => {
    ActivePanelDrag.settlePrior("auto");
    applyTheme(Number(e.target.value));
  });
  element("follow-mode").addEventListener("change", (e) => performToolbar(() => studio.apply_toolbar_action(9, Number(e.target.value))));
  element("tool-mode").addEventListener("change", (e) => performToolbar(() => studio.apply_toolbar_action(0, Number(e.target.value))));
  element("ripple-preview").addEventListener("change", (e) => performToolbar(() => studio.set_ripple_preview_mode(Number(e.target.value))));
  element("y-axis-mode").addEventListener("change", (e) => performToolbar(() => studio.apply_toolbar_action(13, Number(e.target.value))));
  element("extrap-mode").addEventListener("change", (e) => performToolbar(() => studio.apply_toolbar_action(2, Number(e.target.value))));
  element("quat-mode").addEventListener("change", (e) => performToolbar(() => studio.apply_toolbar_action(3, Number(e.target.value))));
  element("isolation-mode").addEventListener("change", (e) => performToolbar(() => studio.apply_toolbar_action(4, Number(e.target.value))));
  element("ruler-mode").addEventListener("change", (e) => performToolbar(() => studio.set_ruler_mode(Number(e.target.value))));
  element("secondary-ruler-mode").addEventListener("change", (e) => performToolbar(() => studio.set_secondary_ruler_mode(Number(e.target.value))));
  element("auto-key-mode").addEventListener("change", (e) => performToolbar(() => studio.set_auto_key_mode(Number(e.target.value))));
  element("retime-pivot-mode").addEventListener("change", (e) => {
    ActivePanelDrag.settlePrior("auto");
    const mode = Number(e.target.value);
    const customTick = mode === 3 ? studio.playhead_tick() : undefined;
    perform(() => studio.set_retime_pivot_mode(mode, customTick));
  });
  element("modifiers").addEventListener("change", (e) => performToolbar(() => studio.set_modifier_mode(Number(e.target.value))));

  for (const btn of element("view-modes").querySelectorAll("button")) {
    btn.addEventListener("click", () => performToolbar(() => studio.apply_toolbar_action(12, Number(btn.dataset.mode))));
  }

  // Interactive Curve Sculpt slider (Begin -> Live -> Commit / Cancel, pointer + keyboard via ActivePanelDrag)
  const sculptSlider = element("sculpt-slider");
  element("sculpt-mode").addEventListener("change", () => ActivePanelDrag.settlePrior("auto"));
  const beginSculptDrag = (pointerId, keyboard = false) => {
    if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
    const mode = Number(element("sculpt-mode").value);
    let started = false;
    if (perform(() => { started = studio.begin_curve_sculpt(mode) === true; }) && started) {
      if (!keyboard) sculptSlider.value = "0";
      ActivePanelDrag.begin({
        kind: "sculptSlider",
        target: sculptSlider,
        pointerId,
        meta: { keyboard },
        onCommit: () => {
          perform(() => studio.commit_curve_sculpt());
        },
        onCancel: () => {
          perform(() => studio.cancel_curve_sculpt());
        },
        onCleanup: () => {
          sculptSlider.value = "0";
        },
      });
      return true;
    }
    sculptSlider.value = "0";
    return false;
  };
  sculptSlider.addEventListener("pointerdown", (ev) => {
    if (ev.button !== 0) return;
    if (!beginSculptDrag(ev.pointerId, false)) {
      ev.preventDefault();
      sculptSlider.value = "0";
    }
  });
  sculptSlider.addEventListener("keydown", (ev) => {
    if (ev.code === "Escape") {
      if (ActivePanelDrag.matches("sculptSlider", sculptSlider)) {
        ActivePanelDrag.handleEscape(ev);
      }
      return;
    }
    if (ev.code === "Enter") {
      if (ActivePanelDrag.matches("sculptSlider", sculptSlider)) {
        ev.preventDefault();
        ev.stopPropagation();
        ActivePanelDrag.commit();
      }
      return;
    }
    if (SLIDER_STEP_KEYS.has(ev.code)) {
      ev.stopPropagation();
      if (!ActivePanelDrag.matches("sculptSlider", sculptSlider)) {
        if (!beginSculptDrag(null, true)) {
          ev.preventDefault();
          sculptSlider.value = "0";
        }
      }
    }
  });
  sculptSlider.addEventListener("input", () => {
    if (!ActivePanelDrag.matches("sculptSlider", sculptSlider)) {
      sculptSlider.value = "0";
      return;
    }
    const mode = Number(element("sculpt-mode").value);
    const raw = Number(sculptSlider.value);
    const factor = mode === 2 ? 1 + raw : mode === 0 || mode === 3 ? (raw + 1) * 0.5 : raw;
    if (!perform(() => studio.update_curve_sculpt(factor))) {
      ActivePanelDrag.cancel();
    }
  });
  sculptSlider.addEventListener("blur", (ev) => {
    handleKeyboardSliderBlur("sculptSlider", sculptSlider, ev);
  });
  sculptSlider.addEventListener("change", () => {
    if (!ActivePanelDrag.matches("sculptSlider", sculptSlider)) {
      sculptSlider.value = "0";
      return;
    }
    if (!ActivePanelDrag.active?.meta?.keyboard) {
      ActivePanelDrag.commit();
    }
  });

  // Right Drawer tabs (Inspector / History)
  for (const tab of document.querySelectorAll(".drawer-tab")) {
    tab.addEventListener("click", () => {
      ActivePanelDrag.settlePrior("auto");
      activeDrawerTab = tab.dataset.tab;
      for (const other of document.querySelectorAll(".drawer-tab")) {
        other.setAttribute("aria-selected", String(other === tab));
      }
      element("inspector-body").hidden = activeDrawerTab !== "inspector";
      element("history-body").hidden = activeDrawerTab !== "history";
    });
  }

  // Outliner Search + Filter Chips
  element("track-search").addEventListener("input", applyOutlinerFilters);
  element("track-filter").addEventListener("change", applyOutlinerFilters);
  for (const chip of element("filter-chips").querySelectorAll("[data-kind]")) {
    chip.addEventListener("click", () => {
      const bit = Number(chip.dataset.kind);
      chipKindMask = bit === 0 ? 0 : (chipKindMask ^ bit);
      syncFilterChipsDom();
      applyOutlinerFilters();
    });
  }
  element("chip-modifiers").addEventListener("click", () => {
    chipModifiersOnly = !chipModifiersOnly;
    syncFilterChipsDom();
    applyOutlinerFilters();
  });
  element("chip-locked").addEventListener("click", () => {
    chipLockedFilter = chipLockedFilter === -1 ? 1 : chipLockedFilter === 1 ? 0 : -1;
    syncFilterChipsDom();
    applyOutlinerFilters();
  });

  // Outliner unified pointer owner for M/S/L Drag-Paint via ActivePanelDrag (suppresses synthetic post-drag click — P2-14!)
  tracks.addEventListener("pointerdown", (event) => {
    const flagBtn = event.target.closest(".flag-btn");
    if (!flagBtn || event.button !== 0 || ActivePanelDrag.isKind("flagPaint")) return;
    const row = flagBtn.closest(".track-row");
    if (!row) return;
    event.preventDefault();
    if (ActivePanelDrag.isActive()) ActivePanelDrag.settlePrior("auto");
    const index = Number(row.dataset.track);
    const gen = Number(row.dataset.generation);
    const flag = Number(flagBtn.dataset.flag);
    const current = flagBtn.getAttribute("aria-pressed") === "true";
    let started = false;
    if (!perform(() => { started = studio.begin_flag_paint(index, gen, flag, !current) === true; }) || !started) {
      return;
    }
    suppressOutlinerClick = true;
    ActivePanelDrag.begin({
      kind: "flagPaint",
      target: tracks,
      pointerId: event.pointerId,
      meta: { flag },
      onCommit: () => {
        perform(() => studio.finish_flag_paint());
        setTimeout(() => { suppressOutlinerClick = false; }, 0);
      },
      onCancel: () => {
        perform(() => studio.cancel_flag_paint());
        suppressOutlinerClick = false;
      },
    });
  });
  tracks.addEventListener("pointermove", (event) => {
    if (!ActivePanelDrag.matches("flagPaint", tracks, event.pointerId)) return;
    const hit = document.elementFromPoint(event.clientX, event.clientY);
    const row = hit?.closest?.(".track-row");
    if (!row) return;
    const index = Number(row.dataset.track);
    const gen = Number(row.dataset.generation);
    perform(() => studio.paint_visit_track(index, gen));
  });

  tracks.addEventListener("dblclick", (event) => {
    if (event.target.closest(".flag-btn, .pin-btn, .row-pin-btn, .track-chevron, .rename-input")) return;
    const row = event.target.closest(".track-row");
    if (!row) return;
    ActivePanelDrag.settlePrior("auto");
    startInlineRename(Number(row.dataset.track), Number(row.dataset.generation));
  });

  tracks.addEventListener("click", (event) => {
    if (event.target.closest(".rename-input")) return;
    const flagBtn = event.target.closest(".flag-btn");
    if (flagBtn) {
      if (suppressOutlinerClick) {
        event.preventDefault();
        event.stopPropagation();
        return;
      }
      ActivePanelDrag.settlePrior("auto");
      const row = flagBtn.closest(".track-row");
      if (row) perform(() => studio.toggle_track_flag(Number(row.dataset.track), Number(row.dataset.generation), Number(flagBtn.dataset.flag)));
      return;
    }
    const row = event.target.closest(".track-row");
    if (!row) return;
    ActivePanelDrag.settlePrior("auto");
    const index = Number(row.dataset.track);
    const gen = Number(row.dataset.generation);
    if (event.target.closest(".track-chevron")) {
      perform(() => studio.toggle_collapsed(index, gen));
      return;
    }
    if (event.target.closest(".row-pin-btn")) {
      perform(() => studio.toggle_pin_row(index, gen));
      return;
    }
    const pinBtn = event.target.closest(".pin-btn");
    if (pinBtn) {
      if (pinBtn.dataset.pinKind === "ruler") {
        perform(() => studio.toggle_ruler_pinned(lastOutlinerStampToken, index, gen));
      } else {
        perform(() => studio.toggle_pin_curve(index, gen));
      }
      return;
    }
    studio.set_focus_region(2);
    syncFocusRegionState(2, false);
    perform(() => studio.select_track(index, gen, event.shiftKey, control(event)));
  });

  tracks.addEventListener("wheel", (event) => {
    event.preventDefault();
    perform(() => studio.scroll_tracks(event.deltaY * wheelFactor(event)));
  }, { passive: false });

  if (typeof studio.load_dsbin !== "function" || typeof studio.export_dsbin !== "function") return;
  element("file-controls").disabled = false;
  const fileInput = element("file-input");
  let importRequest = 0;
  element("import").addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", async () => {
    const file = fileInput.files[0];
    fileInput.value = "";
    if (!file) return;
    const request = ++importRequest;
    if (file.size > maxImportBytes) {
      status(new Error("Choose a .dsbin file up to 64 MiB."));
      return;
    }
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      if (request !== importRequest) return;
      cancelTransientPanelDrags();
      perform(() => {
        studio.load_dsbin(bytes, maxImportBytes);
        syncTimebase();
        playing = false;
        fullResyncRequired = true;
        element("track-search").value = "";
        element("track-filter").value = "all";
        chipKindMask = 0;
        chipModifiersOnly = false;
        chipLockedFilter = -1;
        syncFilterChipsDom();
      });
    } catch (error) {
      if (request === importRequest) status(error);
    }
  });
  element("export").addEventListener("click", () => {
    perform(() => {
      const bytes = studio.export_dsbin();
      const url = URL.createObjectURL(new Blob([bytes], { type: "application/octet-stream" }));
      const download = document.createElement("a");
      download.href = url;
      download.download = "dopesheet-studio.dsbin";
      download.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    });
  });
}

function bindReducedMotion() {
  if (typeof window.matchMedia !== "function") return;
  const query = window.matchMedia("(prefers-reduced-motion: reduce)");
  const sync = () => studio.set_reduced_motion(query.matches);
  sync();
  query.addEventListener?.("change", sync);
}

async function start() {
  try {
    if (!context || !staticContext || !interactionContext) throw new Error("A Canvas2D context is required.");
    const { default: init, WasmStudio } = await import("./pkg/dopesheet_wasm.js");
    await init();
    if (typeof WasmStudio.new_studio_demo === "function") {
      studio = WasmStudio.new_studio_demo(canvas.clientWidth, canvas.clientHeight);
    } else {
      studio = new WasmStudio(canvas.clientWidth, canvas.clientHeight);
    }
    prepareBuffers();
    syncTimebase();
    applyTheme(0);
    bindReducedMotion();
    bindCanvas();
    bindRangeBars();
    bindControls();
    new ResizeObserver(resize).observe(canvas);
    resize();
    element("toolbar").disabled = false;
    element("track-controls").disabled = false;
    element("loading").hidden = true;
    requestRender();
  } catch (error) {
    const node = element("loading");
    node.hidden = false;
    node.textContent = `Build the WebAssembly package first (see examples/web-playground/README.md). ${error.message ?? error}`;
    status(error);
  }
}

start();
