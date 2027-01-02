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
const solid = [];
const HOVER_NONE = 0xffffffff;

const layouts = {
  rows: Float32Array, row_data: Uint32Array, track_names: Uint8Array,
  row_indices: Uint32Array, row_content_y: Float32Array,
  keys_xy: Float32Array, key_ids: Uint32Array,
  summary_keys: Float32Array, summary_data: Uint32Array,
  density_spans: Float32Array, density_data: Uint32Array,
  curve_lines: Float32Array, curve_data: Uint32Array, polyline_points: Float32Array,
  m4_strips: Uint32Array, m4_points: Float32Array,
  graph_keys: Float32Array, graph_key_ids: Uint32Array,
  tangent_handles: Float32Array, tangent_data: Uint32Array,
  clips: Float32Array, clip_data: Uint32Array, clip_labels: Uint8Array,
  media_segments: Float32Array, media_segment_data: Uint32Array,
  crossfades: Float32Array, crossfade_data: Uint32Array, crossfade_envelopes: Uint32Array,
  markers: Float32Array, marker_data: Uint32Array, marker_labels: Uint8Array,
  ruler_ticks: Float32Array, ruler_data: Uint32Array, ruler_labels: Uint8Array,
  playhead_x: Float32Array, loop_range: Float32Array, snap_guides: Float32Array, marquee_rect: Float32Array,
  m4_spans: Float32Array, curve_ranges: Uint32Array, dirty_ranges: Uint32Array,
  selected_rows: Uint32Array, selected_dopesheet_keys: Uint32Array, selected_clips: Uint32Array,
  selected_markers: Uint32Array, selected_curve_segments: Uint32Array, selected_graph_keys: Uint32Array,
  summary_selections: Uint32Array,
  dense_graph_keys: Float32Array, dense_graph_key_ids: Uint32Array, selected_dense_graph_keys: Uint32Array,
  hover_target: Uint32Array,
  snap_guide_data: Uint32Array, retime_cage: Float32Array,
  hold_spans: Float32Array, hold_span_data: Uint32Array,
  clip_fades: Float32Array, clip_fade_data: Uint32Array,
  curve_key_lod_alpha: Uint8Array,
  ghost_keys: Float32Array, ghost_key_data: Uint32Array,
  value_snap_guide: Float32Array,
  loop_selection: Float32Array, work_range: Float32Array,
  hover_time: Float32Array, hover_time_data: Uint32Array,
  drag_feedback: Float32Array, drag_feedback_data: Uint32Array,
};

const buffers = {};
const bufferList = [];
const trackColorMap = new Map();
const rowDimMap = new Map();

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
let rafId = null;
let delayTimerId = null;
let lastFrame = 0;
let fpsStart = 0;
let fpsFrames = 0;
let sourcePeriod = 1n;
let sourceUnitsPerSecond = 1;
let ticksPerSecond = 705_600_000;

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
  };
  for (const [prop, val] of Object.entries(cssMap)) root.style.setProperty(prop, val);
  lastStaticRev = undefined;
  rebuildTrackColors();
  requestRender();
}

function prepareBuffers() {
  if (studio.schema_version() !== 4) throw new Error("Dopesheet Studio requires snapshot schema 4.");
  for (let id = 0; id < Object.keys(layouts).length; id++) {
    const name = studio.buffer_name(id);
    const ArrayType = layouts[name];
    if (!ArrayType || buffers[name]) throw new Error(`Unknown or duplicate snapshot buffer ${id}`);
    buffers[name] = {
      data: new ArrayType(0),
      length: 0,
      stride: studio[`${name}_stride`](),
    };
    bufferList[id] = buffers[name];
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

function rebuildTrackColors() {
  trackColorMap.clear();
  rowDimMap.clear();
  if (!palette || !buffers.row_data) return;
  const { row_data: info } = buffers;
  for (let m = 0; m < info.length; m += info.stride) {
    const idx = info.data[m];
    const kind = info.data[m + 3];
    const flags = info.data[m + 4];
    trackColorMap.set(idx, resolveRowColor(idx, kind, flags));
    rowDimMap.set(idx, Boolean(flags & ((1 << 6) | (1 << 7))));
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

function drawRows(top, bottom) {
  const { rows, row_data: info, row_indices } = buffers;
  context.save();
  clipRect(0, top, width, bottom - top);
  for (let i = 0, m = 0; i < rows.length; i += rows.stride, m += info.stride) {
    const y = rows.data[i];
    const h = rows.data[i + 1];
    const kind = info.data[m + 3];
    const flags = info.data[m + 4];
    const r = i / rows.stride;
    context.fillStyle = kind === 0 ? palette.group_row : row_indices.data[r] % 2 ? palette.alternate_row : palette.row;
    context.fillRect(0, y, width, h);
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
  context.restore();
}

function drawRuler(top) {
  const { ruler_ticks: ticks, ruler_data: info, ruler_labels: labels } = buffers;
  context.fillStyle = palette.header;
  context.fillRect(0, 0, width, top);
  context.font = `11px ${mono}`;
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
    strokeLine(x, top, x, height);
    context.globalAlpha = strength;
    context.strokeStyle = tier === 2 ? palette.grid : palette.grid_minor;
    strokeLine(x, top - (tier === 2 ? 12 : tier === 1 ? 8 : 4), x, top);
    if (alpha > 0.15 && info.data[m + 4] && x + 4 >= labelRight) {
      const text = label(labels, info.data[m + 3], info.data[m + 4]);
      const textWidth = context.measureText(text).width;
      if (x + 4 + textWidth <= width) {
        context.globalAlpha = alpha;
        context.fillStyle = tier === 2 ? palette.text : palette.muted_text;
        context.fillText(text, x + 4, 21);
        labelRight = x + 4 + textWidth + 8;
      }
    }
  }
  context.globalAlpha = 1;
  context.fillStyle = palette.border;
  context.fillRect(0, top - 1, width, 1);
}

function drawKey(x, y, size, interpolation, color, flags, alpha = 1) {
  const prevAlpha = context.globalAlpha;
  context.globalAlpha = prevAlpha * alpha;
  const selected = (flags & 1) !== 0;
  const hovered = (flags & 2) !== 0;
  context.fillStyle = selected ? palette.selection : color;
  context.strokeStyle = hovered ? palette.hover_accent : selected ? palette.text : palette.canvas;
  context.lineWidth = hovered ? 1.6 : 1;
  context.beginPath();
  if (interpolation === 0) {
    context.rect(x - size * 0.8, y - size * 0.8, size * 1.6, size * 1.6);
  } else if (interpolation === 3) {
    context.arc(x, y, size * 0.84, 0, Math.PI * 2);
  } else {
    context.moveTo(x, y - size);
    context.lineTo(x + size, y);
    context.lineTo(x, y + size);
    context.lineTo(x - size, y);
    context.closePath();
  }
  context.fill();
  context.stroke();
  if (flags & 4) {
    context.fillStyle = palette.canvas;
    context.fillRect(x - 1, y - 2, 2, 4);
  }
  context.globalAlpha = prevAlpha;
}

function drawHoldSpans() {
  const { hold_spans: holds, hold_span_data: data } = buffers;
  if (!holds.length) return;
  context.lineWidth = 2;
  for (let i = 0, m = 0; i < holds.length; i += holds.stride, m += data.stride) {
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

function drawSheet(top, bottom) {
  const { density_spans: density, summary_keys: summaries, summary_data: summaryInfo, keys_xy: keys, key_ids: ids } = buffers;
  context.save();
  clipRect(0, top, width, bottom - top);
  drawHoldSpans();
  context.fillStyle = palette.loop_active;
  for (let i = 0; i < density.length; i += density.stride) {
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
    const collapsed = (summaryInfo.data[m + 5] & 1) !== 0;
    const x = summaries.data[i];
    const y = summaries.data[i + 1];
    if (collapsed) {
      drawKey(x, y, 4.4, 1, palette.text, 0, 0.92);
    } else {
      drawKey(x, y, 3.2, 1, palette.muted_text, 0, 0.72);
    }
  }
  for (let i = 0, m = 0; i < keys.length; i += keys.stride, m += ids.stride) {
    const trackIdx = ids.data[m];
    const flags = ids.data[m + 7];
    const alpha = isTrackDimmed(trackIdx) ? 0.35 : 1;
    drawKey(keys.data[i], keys.data[i + 1], 5.0, ids.data[m + 6], trackColor(trackIdx), flags, alpha);
  }
  drawClips();
  drawMarkers();
  context.restore();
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
    const py = y + h * (1 - w);
    context.lineTo(x, py);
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

function drawClips() {
  const {
    clips, clip_data: info, clip_labels: labels,
    clip_fades: fadesBuf, clip_fade_data: fadeFlagsBuf,
    media_segments: media, media_segment_data: mediaInfo,
  } = buffers;
  for (let idx = 0, i = 0, m = 0; i < clips.length; idx++, i += clips.stride, m += info.stride) {
    const x0 = clips.data[i];
    const x1 = clips.data[i + 1];
    const y = clips.data[i + 2] + 4;
    const h = clips.data[i + 3] - 8;
    const span = x1 - x0;
    if (span < 1 || h <= 0) continue;
    const trackIdx = info.data[m];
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
    context.globalAlpha = dimmed ? 0.35 : 0.65;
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

    // Schema 4 embedded clip fades (fade_in & fade_out)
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

    // Draw fade corner drag handles outside clip() so they remain crisp on the top corners.
    if (inFlags & 2) drawFadeHandle(fadesBuf.data[fi + 2], y + 3, false);
    if (outFlags & 2) drawFadeHandle(fadesBuf.data[fi + 6], y + 3, false);
  }

  const { crossfades: fades, crossfade_data: fadeInfo } = buffers;
  for (let i = 0, m = 0; i < fades.length; i += fades.stride, m += fadeInfo.stride) {
    const x0 = fades.data[i];
    const x1 = fades.data[i + 1];
    const y = fades.data[i + 2] + 4;
    const h = fades.data[i + 3] - 8;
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

function drawMarkers() {
  const { markers, marker_data: info, marker_labels: labels, rows, row_data: rowInfo } = buffers;
  const rowOffsets = new Map();
  for (let i = 0, r = 0; i < rows.length; i += rows.stride, r += rowInfo.stride) {
    rowOffsets.set(rowInfo.data[r], i);
  }
  for (let i = 0, m = 0; i < markers.length; i += markers.stride, m += info.stride) {
    const row = rowOffsets.get(info.data[m]);
    if (row === undefined) continue;
    const rowTop = rows.data[row];
    const rowHeight = rows.data[row + 1];
    const center = rowTop + rowHeight * 0.5;
    const x0 = markers.data[i];
    const x1 = markers.data[i + 1];
    const token = info.data[m + 4] & 0xffffff;
    const color = token ? "#" + token.toString(16).padStart(6, "0") : palette.marker;
    const text = label(labels, info.data[m + 7], info.data[m + 8]);
    context.save();
    clipRect(0, rowTop, width, rowHeight);
    context.fillStyle = color;
    if (info.data[m + 6]) {
      const span = x1 - x0;
      const band = Math.min(16, rowHeight);
      const y = center - band * 0.5;
      context.globalAlpha = 0.18;
      context.fillRect(x0, y, span, band);
      context.globalAlpha = 1;
      context.fillRect(x0, y, span, 1);
      context.fillRect(x0, y, 2, band);
      context.fillRect(x1 - 1, y, 1, band);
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

function drawGraph(top) {
  const { m4_strips: strips, m4_points: points, curve_ranges: ranges, curve_key_lod_alpha: lod } = buffers;
  context.save();
  clipRect(0, top, width, height - top);
  const ticks = studio.value_axis_ticks(56);
  drawValueGrid(ticks);
  context.lineJoin = "round";
  context.lineCap = "round";
  for (let i = 0; i < strips.length; i += strips.stride) {
    const trackIdx = strips.data[i];
    const dim = isTrackDimmed(trackIdx) ? 0.35 : 1;
    context.strokeStyle = trackColor(trackIdx);
    context.beginPath();
    tracePoints(points, strips.data[i + 2], strips.data[i + 3]);
    context.globalAlpha = 0.13 * dim;
    context.lineWidth = 4;
    context.stroke();
    context.globalAlpha = 0.9 * dim;
    context.lineWidth = 1.15;
    context.stroke();
  }
  const spans = buffers.m4_spans;
  for (let r = 0; r < ranges.length; r += ranges.stride) {
    const trackIdx = ranges.data[r];
    context.globalAlpha = isTrackDimmed(trackIdx) ? 0.22 : 0.65;
    context.fillStyle = trackColor(trackIdx);
    const start = ranges.data[r + 12] * spans.stride;
    const end = start + ranges.data[r + 13] * spans.stride;
    for (let j = start; j < end; j += spans.stride) {
      const p = spans.data;
      context.fillRect(p[j], p[j + 2], Math.max(1, p[j + 1] - p[j]), Math.max(1, p[j + 3] - p[j + 2]));
    }
  }
  drawCurveSegments(null);
  context.globalAlpha = 1;
  drawValueLabels(ticks, top);
  const { graph_keys: keys, graph_key_ids: ids } = buffers;
  for (let curveIdx = 0, r = 0; r < ranges.length; curveIdx++, r += ranges.stride) {
    const alpha = curveIdx < lod.length ? lod.data[curveIdx] / 255 : 1;
    if (alpha <= 0.01) continue;
    const trackIdx = ranges.data[r];
    const keyAlpha = alpha * (isTrackDimmed(trackIdx) ? 0.35 : 1);
    const kStart = ranges.data[r + 10];
    const kEnd = kStart + ranges.data[r + 11];
    for (let k = kStart; k < kEnd; k++) {
      const i = k * keys.stride;
      const m = k * ids.stride;
      drawKey(keys.data[i], keys.data[i + 1], 3.6, ids.data[m + 4], trackColor(ids.data[m]), 0, keyAlpha);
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
  let lastTrack = -1;
  let lastCap;
  context.lineJoin = "round";
  context.lineWidth = selected ? 2.4 : 1.6;
  for (let n = 0; n < count; n++) {
    const index = selected ? selected.data[n] : n;
    const m = index * info.stride;
    const i = index * lines.stride;
    const track = info.data[m];
    const metadata = info.data[m + 3];
    const startFlags = metadata & 0xff;
    const endFlags = (metadata >>> 8) & 0xff;
    const origin = (metadata >>> 16) & 0xff;
    const cap = ((startFlags | endFlags) & 0x18) || (origin & 8) ? "butt" : "round";
    if (track !== lastTrack || cap !== lastCap) {
      if (lastTrack >= 0) context.stroke();
      context.strokeStyle = selected ? palette.selection : trackColor(track);
      context.globalAlpha = selected ? 1 : (isTrackDimmed(track) ? 0.3 : 0.88);
      context.lineCap = cap;
      context.beginPath();
      lastTrack = track;
      lastCap = cap;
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
    }
  }
  if (lastTrack >= 0) context.stroke();
  context.globalAlpha = 1;
}

function drawControls() {
  const { dense_graph_keys: keys, dense_graph_key_ids: ids, tangent_handles: handles, tangent_data: info } = buffers;
  for (let i = 0, m = 0; i < handles.length; i += handles.stride, m += info.stride) {
    const x = handles.data[i + 2];
    const y = handles.data[i + 3];
    const flags = info.data[m + 5];
    const selected = (flags & 1) !== 0;
    const hovered = (flags & 2) !== 0;
    const mode = (flags >>> 4) & 0xf;
    const modeColor = palette.tangent_colors[mode] ?? palette.muted_text;
    context.strokeStyle = hovered ? palette.hover_accent : selected ? palette.selection : modeColor;
    context.lineWidth = hovered || selected ? 1.5 : 1.1;
    context.setLineDash(tangentDash);
    strokeLine(handles.data[i], handles.data[i + 1], x, y);
    context.setLineDash(solid);
    context.fillStyle = selected ? palette.selection : palette.canvas;
    context.beginPath();
    context.arc(x, y, hovered ? 4.2 : selected ? 3.8 : 3.0, 0, Math.PI * 2);
    context.fill();
    context.stroke();
  }
  highlightRecords(buffers.selected_dense_graph_keys, 3, (index, flags) => {
    const i = index * keys.stride;
    const m = index * ids.stride;
    drawKey(keys.data[i], keys.data[i + 1], flags & 1 ? 5.5 : 3.8, ids.data[m + 4], trackColor(ids.data[m]), flags);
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

function drawInteraction(top) {
  const bottom = studio.dopesheet_bottom_px();
  const graph = studio.graph_top_px();
  if (bottom !== undefined) {
    context.save();
    clipRect(0, top, width, bottom - top);
    const {
      rows, keys_xy: keys, key_ids: ids, summary_keys: summaries, summary_selections: selected,
      clips, clip_fades: fadesBuf, clip_fade_data: fadeFlagsBuf, markers, hover_target: hover,
    } = buffers;
    highlightRecords(buffers.selected_rows, 0, (index, flags) => {
      const i = index * rows.stride;
      context.fillStyle = flags & 1 ? palette.selection_fill : palette.hover_row;
      context.globalAlpha = flags & 1 ? 1 : 0.45;
      context.fillRect(0, rows.data[i], width, rows.data[i + 1]);
      context.globalAlpha = 1;
    });
    for (let i = 0; i < selected.length; i += selected.stride) {
      const idx = selected.data[i];
      const j = idx * summaries.stride;
      const selBits = selected.data[i + 1];
      const allSelected = (selBits & 1) !== 0;
      const anySelected = (selBits & 2) !== 0;
      if (allSelected) {
        drawKey(summaries.data[j], summaries.data[j + 1], 4.4, 1, palette.selection, 1);
      } else if (anySelected) {
        // Partial selection: distinct hollow selection ring without misusing hover stroke.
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
      drawKey(keys.data[i], keys.data[i + 1], 6.4, ids.data[m + 6], trackColor(ids.data[m]), flags | ids.data[m + 7]);
    });
    context.lineWidth = 1.6;
    highlightRecords(buffers.selected_clips, 4, (index, flags) => {
      const i = index * clips.stride;
      const p = clips.data;
      context.strokeStyle = flags & 2 && !(flags & 1) ? palette.hover_accent : palette.selection;
      context.beginPath();
      context.roundRect(p[i], p[i + 2] + 4, p[i + 1] - p[i], p[i + 3] - 8, 4);
      context.stroke();
    });
    // Highlight hovered ClipFadeHandle (hover kind 7)
    if (hover.length >= 13 && hover.data[0] === 7 && hover.data[10] !== HOVER_NONE) {
      const clipIdx = hover.data[10];
      const outgoing = hover.data[5] === 1;
      const ci = clipIdx * clips.stride;
      const fi = clipIdx * fadesBuf.stride;
      const fm = clipIdx * fadeFlagsBuf.stride;
      const flags = fadeFlagsBuf.data[fm + (outgoing ? 1 : 0)];
      if (flags & 2) {
        const hx = fadesBuf.data[fi + (outgoing ? 6 : 2)];
        drawFadeHandle(hx, clips.data[ci + 2] + 7, true);
      }
    }
    highlightRecords(buffers.selected_markers, 5, (index, flags) => {
      const i = index * markers.stride;
      const p = markers.data;
      const row = buffers.marker_data.data[index * buffers.marker_data.stride];
      context.strokeStyle = flags & 2 && !(flags & 1) ? palette.hover_accent : palette.selection;
      for (let j = 0; j < rows.length; j += rows.stride) {
        if (buffers.row_data.data[j / rows.stride * buffers.row_data.stride] !== row) continue;
        const y = rows.data[j] + rows.data[j + 1] / 2;
        context.strokeRect(p[i] - 5, y - 9, p[i + 1] - p[i] + 10, 18);
        break;
      }
    });
    context.restore();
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
      drawKey(keys.data[i], keys.data[i + 1], 5.5, ids.data[m + 4], trackColor(ids.data[m]), flags);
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

function drawLoopRibbon() {
  const { loop_selection: loopSel, work_range: work, hover_target: hover } = buffers;
  const top = studio.ruler_height_px();
  if (work.length >= 2) {
    const wx0 = Math.max(0, work.data[0]);
    const wx1 = Math.min(width, work.data[1]);
    if (wx1 > wx0) {
      context.save();
      context.fillStyle = palette.work_range;
      context.fillRect(wx0, 0, wx1 - wx0, top);
      context.restore();
    }
  }
  if (loopSel.length < 3) return;
  const left = loopSel.data[0];
  const right = loopSel.data[1];
  const enabled = loopSel.data[2] >= 0.5;
  const span = right - left;
  if (span <= 0) return;
  const hoverKind = hover.length >= 13 ? hover.data[0] : 0;
  const bodyHot = hoverKind === 9;
  const leftHot = hoverKind === 8 && hover.data[5] === 0;
  const rightHot = hoverKind === 8 && hover.data[5] === 1;
  const baseColor = enabled ? palette.loop_active : palette.loop_inactive;
  context.save();
  context.fillStyle = baseColor;
  context.globalAlpha = enabled ? (bodyHot ? 0.38 : 0.24) : (bodyHot ? 0.22 : 0.12);
  context.fillRect(left, 0, span, 9);
  context.globalAlpha = enabled ? 1 : 0.65;
  context.fillRect(left, 0, span, 2.5);
  // Left & right draggable end-cap handles
  const drawCap = (x, hot) => {
    context.fillStyle = hot ? palette.hover_accent : baseColor;
    context.fillRect(x - 2.5, 0, 5, 9);
  };
  drawCap(left, leftHot);
  drawCap(right, rightHot);
  context.restore();
}

function drawGhostKeys(rulerHeight, sheetBottom, graphTop) {
  const { ghost_keys: ghosts, ghost_key_data: data } = buffers;
  if (!ghosts.length) return;
  context.save();
  context.strokeStyle = palette.ghost_key;
  context.fillStyle = palette.ghost_key;
  context.lineWidth = 1.25;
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
  for (let i = 0, m = 0; i < ghosts.length; i += ghosts.stride, m += data.stride) {
    const x = ghosts.data[i];
    const flags = data.data[m + 5];
    if ((flags & 1) && sheetBottom !== undefined) {
      const sy = ghosts.data[i + 1];
      if (sy >= rulerHeight && sy <= sheetBottom) drawDiamond(x, sy, 4.8);
    }
    if ((flags & 2) && graphTop !== undefined) {
      const gy = ghosts.data[i + 2];
      if (gy >= graphTop && gy <= height) drawDiamond(x, gy, 4.4);
    }
  }
  context.restore();
}

function formatDragFeedback() {
  const { drag_feedback: f, drag_feedback_data: d } = buffers;
  if (f.length < 6 || d.length < 6) return null;
  const kind = d.data[0];
  if (!kind) return null;
  const flags = d.data[1];
  const t0 = signedTick(d.data, 2);
  const t1 = signedTick(d.data, 4);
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
    case 10:
      clamped = (flags & 3) !== 0;
      text = `Clip Δt ${formatTickSeconds(t0, true)}  Dur ${formatTickSeconds(t1)}` + (clamped ? "  [Limit]" : "");
      break;
    case 11: {
      const curveNames = ["Lin", "Smooth", "Bezier", `Exp ${v0.toFixed(1)}`];
      const curveLabel = curveNames[(flags >>> 4) & 0xf] ?? "Fade";
      text = `Fade ${flags & 1 ? "Out" : "In"} ${formatTickSeconds(t0)} (${curveLabel})`;
      break;
    }
    case 12:
      text = `Loop ${formatTickSeconds(t0)} – ${formatTickSeconds(t1)}`;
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

function drawOverlays(rulerHeight) {
  const {
    marquee_rect: marquee, snap_guides: guides, value_snap_guide: vguide,
    retime_cage: cage, hover_time: hoverTime,
  } = buffers;
  const sheetBottom = studio.dopesheet_bottom_px();
  const graphTop = studio.graph_top_px();

  drawLoopRibbon();

  if (hoverTime.length >= 1) {
    const hx = Math.floor(hoverTime.data[0]) + 0.5;
    if (hx >= 0 && hx <= width) {
      context.save();
      context.strokeStyle = palette.muted_text;
      context.globalAlpha = 0.34;
      context.lineWidth = 1;
      strokeLine(hx, rulerHeight, hx, height);
      context.globalAlpha = 0.7;
      strokeLine(hx, rulerHeight - 6, hx, rulerHeight);
      context.restore();
    }
  }

  drawGhostKeys(rulerHeight, sheetBottom, graphTop);

  if (cage.length) {
    drawCagePane(cage.data, 6, rulerHeight, sheetBottom);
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
    for (let i = 0; i < guides.length; i++) strokeLine(guides.data[i], rulerHeight, guides.data[i], height);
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
    strokeLine(Math.floor(x) + 0.5, rulerHeight - 8, Math.floor(x) + 0.5, height);
    context.fillStyle = palette.playhead;
    context.beginPath();
    context.moveTo(x - 5.5, rulerHeight - 13);
    context.lineTo(x + 5.5, rulerHeight - 13);
    context.lineTo(x + 5.5, rulerHeight - 7);
    context.lineTo(x, rulerHeight - 1);
    context.lineTo(x - 5.5, rulerHeight - 7);
    context.closePath();
    context.fill();
  }

  drawDragFeedbackPill();
}

function drawStatic() {
  const rulerHeight = studio.ruler_height_px();
  const sheetBottom = studio.dopesheet_bottom_px();
  const graphTop = studio.graph_top_px();
  context.setTransform(canvas.width / width, 0, 0, canvas.height / height, 0, 0);
  context.fillStyle = palette.canvas;
  context.fillRect(0, 0, width, height);
  if (sheetBottom !== undefined) drawRows(rulerHeight, sheetBottom);
  drawRuler(rulerHeight);
  if (sheetBottom !== undefined) drawSheet(rulerHeight, sheetBottom);
  if (graphTop !== undefined) drawGraph(graphTop);
  staticContext.drawImage(canvas, 0, 0);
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
    if (interactionChanged) drawInteraction(studio.ruler_height_px());
    if (interactionChanged || overlayDirty || playhead !== lastPlayheadRev) {
      drawOverlays(studio.ruler_height_px());
    }
    lastInteractionRev = interaction;
    lastSelectionRev = selection;
    updateToolbar(stats, fresh || dirty);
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
  const flags = document.createElement("span");
  flags.className = "track-flags";
  for (const [code, lbl, title] of [["0", "M", "Mute"], ["1", "S", "Solo"], ["2", "L", "Lock"]]) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "flag-btn";
    btn.dataset.flag = code;
    btn.textContent = lbl;
    btn.title = title;
    btn.setAttribute("aria-pressed", "false");
    flags.append(btn);
  }
  row.append(accent, chevron, icon, name, mod, flags);
  tracks.append(row);
  return row;
}

function updateTracks(count) {
  const { rows, row_data: info, track_names: names } = buffers;
  const top = studio.ruler_height_px();
  const bottom = studio.dopesheet_bottom_px() ?? height;
  tracks.style.height = `${Math.max(0, bottom - top)}px`;
  element("empty-tracks").hidden = count !== 0;
  let selected = 0;
  for (let row = 0; row < count; row++) {
    const node = tracks.children[row] ?? makeTrackRow();
    const i = row * rows.stride;
    const m = row * info.stride;
    const index = info.data[m];
    const kind = info.data[m + 3];
    const flags = info.data[m + 4];
    const collapsed = (flags & (1 << 1)) !== 0;
    const muted = (flags & (1 << 2)) !== 0;
    const solo = (flags & (1 << 3)) !== 0;
    const locked = (flags & (1 << 4)) !== 0;
    const inheritedMuted = (flags & (1 << 6)) !== 0;
    const soloDimmed = (flags & (1 << 7)) !== 0;
    const hasModifiers = (flags & (1 << 8)) !== 0;
    const name = label(names, info.data[m + 6], info.data[m + 7]);

    node.hidden = false;
    node.style.top = `${rows.data[i] - top}px`;
    node.style.height = `${rows.data[i + 1]}px`;
    node.style.setProperty("--depth", Math.min(8, info.data[m + 2]));
    node.style.setProperty("--track-color", trackColor(index));
    node.dataset.track = index;
    node.dataset.generation = info.data[m + 1];
    node.dataset.kind = kind;
    node.dataset.odd = Boolean(buffers.row_indices.data[row] % 2);
    node.dataset.dimmed = String(inheritedMuted || soloDimmed);

    const isSelected = selected < buffers.selected_rows.length && buffers.selected_rows.data[selected] === row;
    node.setAttribute("aria-selected", String(isSelected));
    if (isSelected) selected++;

    const chevron = node.children[1];
    chevron.hidden = kind !== 0;
    chevron.textContent = collapsed ? "▸" : "▾";
    if (node.children[3].textContent !== name) node.children[3].textContent = name;
    node.children[4].hidden = !hasModifiers;
    const flagBtns = node.children[5].children;
    flagBtns[0].setAttribute("aria-pressed", String(muted));
    flagBtns[1].setAttribute("aria-pressed", String(solo));
    flagBtns[2].setAttribute("aria-pressed", String(locked));
    node.title = name;
  }
  for (let row = count; row < tracks.children.length && !tracks.children[row].hidden; row++) {
    tracks.children[row].hidden = true;
  }
}

function updateToolbar(stats, refresh) {
  if (refresh || playing !== stats.is_playing) {
    playing = stats.is_playing;
    element("play").setAttribute("aria-pressed", String(playing));
    element("play-label").textContent = playing ? "Pause" : "Play";
  }
  element("playhead").textContent = stats.playhead_readout;
  element("rebuild-time").textContent = `Rebuild: ${(stats.rebuild_us / 1000).toFixed(2)} ms`;
  if (!refresh) return;
  element("loop").setAttribute("aria-pressed", String(studio.loop_enabled()));
  element("retime").setAttribute("aria-pressed", String(studio.retime_cage_enabled()));
  element("undo").disabled = !stats.can_undo;
  element("redo").disabled = !stats.can_redo;
  const canProcess = studio.can_process_selection();
  element("simplify").disabled = !canProcess;
  element("bake").disabled = !canProcess;
  const modifierMode = studio.modifier_mode();
  element("modifiers").disabled = modifierMode === undefined;
  element("modifiers").value = modifierMode ?? 0;

  const keyCount = element("key-count");
  keyCount.textContent = `${integers.format(stats.max_track_keys)} keys`;
  keyCount.title = `Largest track. ${integers.format(stats.total_doc_keys)} keys in the document.`;
  const m4 = element("m4-count");
  m4.hidden = !stats.m4_strips;
  m4.textContent = `${integers.format(buffers.m4_points.length / buffers.m4_points.stride)} M4 points`;
}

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

// On-demand rAF scheduler driven strictly by RepaintHint (Idle=0, Continuous=1, AfterMs=2).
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
    // Keep lastFrame intact so the scheduled wake computes real elapsed dt for dwell timers!
    if (delayTimerId === null) {
      delayTimerId = setTimeout(() => {
        delayTimerId = null;
        if (rafId === null) rafId = requestAnimationFrame(frame);
      }, Math.max(1, afterMs));
    }
    return;
  }
  // Idle: stop rAF loop completely until the next input/UI event.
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
  if (hintCode === 1 || hintCode === 2) {
    lastFrame = now;
  }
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

function control(event) {
  return event.ctrlKey || event.metaKey;
}

function wheelFactor(event) {
  return event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? height : 1;
}

function wheelGranularity(event) {
  return event.deltaMode === 1 ? 1 : event.deltaMode === 2 ? 2 : 0;
}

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
    cancelPointer();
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

function cancelPointer() {
  lastPointer = null;
  try {
    if (mutate(() => studio.cancel_interaction())) requestRender();
    canvas.style.cursor = "default";
  } catch (error) {
    status(error);
  }
}

function bindCanvas() {
  canvas.addEventListener("contextmenu", (event) => event.preventDefault());
  canvas.addEventListener("pointerdown", (event) => {
    if (pointer !== null || (event.button !== 0 && event.button !== 1)) return;
    event.preventDefault();
    canvas.focus({ preventScroll: true });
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
      cancelPointer();
      status(error);
    }
  });
  canvas.addEventListener("pointerup", (event) => {
    if (pointer === event.pointerId && (event.buttons & capturedMask) === 0) {
      finishPointer(rememberPointer(event));
    }
  });
  canvas.addEventListener("pointerleave", () => {
    if (pointer === null) cancelPointer();
  });
  for (const type of ["pointercancel", "lostpointercapture"]) {
    canvas.addEventListener(type, (event) => {
      if (pointer === event.pointerId) cancelPointer();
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
  window.addEventListener("blur", cancelPointer);
  window.addEventListener("keydown", (event) => {
    const activeGesture = pointer !== null;
    if (event.code !== "Escape" || !activeGesture) {
      if (event.target.matches?.("input, select, textarea, [contenteditable]")) return;
      if (event.target.matches?.("button, a, [role='button'], [role='menuitem']")) return;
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

function syncTimebase() {
  const tps = studio.ticks_per_second();
  ticksPerSecond = Number(tps);
  sourcePeriod = tps << 64n;
  sourceUnitsPerSecond = Number(sourcePeriod);
}

function bindControls() {
  const actions = {
    play: () => studio.toggle_play(),
    stop: () => studio.stop_playback(),
    loop: () => studio.set_loop_enabled(!studio.loop_enabled()),
    retime: () => studio.set_retime_cage_enabled(!studio.retime_cage_enabled()),
    undo: () => studio.undo(),
    redo: () => studio.redo(),
    fit: () => studio.fit_all(),
    simplify: () => studio.simplify_selected_track(0.01),
    bake: () => studio.bake_selected_track(),
  };
  for (const [id, action] of Object.entries(actions)) {
    element(id).addEventListener("click", () => perform(action));
  }

  element("theme-preset").addEventListener("change", (event) => {
    applyTheme(Number(event.target.value));
  });
  element("follow-mode").addEventListener("change", (event) => {
    perform(() => studio.set_follow_mode(Number(event.target.value)));
  });
  element("tool-mode").addEventListener("change", (event) => {
    perform(() => studio.set_tool_mode(Number(event.target.value)));
  });

  const modeButtons = element("view-modes").querySelectorAll("button");
  for (const button of modeButtons) {
    button.addEventListener("click", () => {
      if (perform(() => studio.set_view_mode(Number(button.dataset.mode)))) {
        for (const option of modeButtons) option.setAttribute("aria-pressed", String(option === button));
      }
    });
  }
  element("ruler-mode").addEventListener("change", (event) => {
    perform(() => studio.set_ruler_mode(Number(event.target.value)));
  });
  element("modifiers").addEventListener("change", (event) => {
    perform(() => studio.set_modifier_mode(Number(event.target.value)));
  });

  const search = element("track-search");
  const trackFilter = element("track-filter");
  const filter = () => {
    const mode = trackFilter.value;
    perform(() => studio.set_track_filter(search.value, mode === "animated" || mode === "both", mode === "selected" || mode === "both"));
  };
  search.addEventListener("input", filter);
  trackFilter.addEventListener("change", filter);
  tracks.addEventListener("click", (event) => {
    const row = event.target.closest(".track-row");
    if (!row) return;
    const index = Number(row.dataset.track);
    const gen = Number(row.dataset.generation);
    if (event.target.closest(".track-chevron")) {
      perform(() => studio.toggle_collapsed(index, gen));
      return;
    }
    const flagBtn = event.target.closest(".flag-btn");
    if (flagBtn) {
      perform(() => studio.toggle_track_flag(index, gen, Number(flagBtn.dataset.flag)));
      return;
    }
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
      perform(() => {
        studio.load_dsbin(bytes, maxImportBytes);
        syncTimebase();
        playing = false;
        search.value = "";
        trackFilter.value = "all";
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
      for (const button of element("view-modes").querySelectorAll("button")) {
        button.setAttribute("aria-pressed", String(button.dataset.mode === "0"));
      }
      element("ruler-mode").value = "0";
    }
    prepareBuffers();
    applyTheme(0);
    bindReducedMotion();
    syncTimebase();
    resize();
    bindCanvas();
    bindControls();
    new ResizeObserver(resize).observe(canvas);
    element("loading").hidden = true;
    for (const id of ["toolbar", "track-controls"]) element(id).disabled = false;
    requestRender();
  } catch (error) {
    element("loading").textContent = "Could not start the studio. See README.md to build the WASM package and serve this directory over HTTP.";
    status(error);
  }
}

start();
