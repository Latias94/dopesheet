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
const colors = ["#a7adc0", "#f4bb78", "#e19fd3", "#9bb1ff", "#70dabc", "#77b7f0", "#e9a3aa"];
const clipColors = ["#33496c", "#4a3e63", "#284f52"];
const clipEdges = ["#6c94cd", "#a087c4", "#63a99d"];
const mono = '"Cascadia Mono", Consolas, monospace';
const sans = '"Segoe UI", system-ui, sans-serif';
const maxImportBytes = 64 * 1024 * 1024;
const tangentDash = [3, 3];
const guideDash = [4, 3];
const solid = [];
const repeatingKeys = new Set(["ArrowLeft", "ArrowRight", "Equal", "NumpadAdd", "Minus", "NumpadSubtract"]);

const layouts = {
  rows: Float32Array, row_data: Uint32Array, track_names: Uint8Array,
  row_indices: Uint32Array, row_content_y: Float32Array,
  keys_xy: Float32Array, key_ids: Uint32Array,
  summary_keys: Float32Array, summary_data: Uint32Array, density_spans: Float32Array, density_data: Uint32Array,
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
  summary_selections: Uint32Array, dense_graph_keys: Float32Array, dense_graph_key_ids: Uint32Array, selected_dense_graph_keys: Uint32Array,
  hover_target: Uint32Array,
  snap_guide_data: Uint32Array, retime_cage: Float32Array,
};

const buffers = {};
const bufferList = [];
let studio;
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
let lastFrame = 0;
let fpsStart = 0;
let fpsFrames = 0;
let sourcePeriod = 1n;
let sourceUnitsPerSecond = 1;

function prepareBuffers() {
  if (studio.schema_version() !== 3) throw new Error("Dopesheet Studio requires snapshot schema 3.");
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

function trackColor(index) {
  return colors[index % colors.length];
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
    const group = info.data[m + 3] === 0;
    const r = i / rows.stride;
    context.fillStyle = group ? "#232631" : row_indices.data[r] % 2 ? "#1b1e27" : "#1f222c";
    context.fillRect(0, y, width, h);
    context.fillStyle = "#30333d";
    context.fillRect(0, y + h - 1, width, 1);
  }
  context.restore();
}

function drawRuler(top) {
  const { ruler_ticks: ticks, ruler_data: info, ruler_labels: labels } = buffers;
  context.fillStyle = "#222530";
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
    context.globalAlpha = strength * (tier === 2 ? 0.55 : tier === 1 ? 0.25 : 0.14);
    context.strokeStyle = "#576074";
    strokeLine(x, top, x, height);
    context.globalAlpha = strength;
    context.strokeStyle = tier === 2 ? "#8e98b2" : "#52596a";
    strokeLine(x, top - (tier === 2 ? 12 : tier === 1 ? 8 : 4), x, top);
    if (alpha > 0.15 && info.data[m + 4] && x + 4 >= labelRight) {
      const text = label(labels, info.data[m + 3], info.data[m + 4]);
      const textWidth = context.measureText(text).width;
      if (x + 4 + textWidth <= width) {
        context.globalAlpha = alpha;
        context.fillStyle = tier === 2 ? "#ecedf7" : "#b2bbd0";
        context.fillText(text, x + 4, 16);
        labelRight = x + 4 + textWidth + 8;
      }
    }
  }
  context.globalAlpha = 1;
  context.fillStyle = "#3b3e4b";
  context.fillRect(0, top - 1, width, 1);
}

function drawKey(x, y, size, interpolation, color, flags) {
  context.fillStyle = flags & 1 ? "#ffe1b2" : color;
  context.strokeStyle = flags & 3 ? "#fff0d3" : "#151824";
  context.lineWidth = 1;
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
    context.fillStyle = "#171621";
    context.fillRect(x - 1, y - 2, 2, 4);
  }
}

function drawSheet(top, bottom) {
  const { density_spans: density, summary_keys: summaries, keys_xy: keys, key_ids: ids } = buffers;
  context.save();
  clipRect(0, top, width, bottom - top);
  context.fillStyle = "#5ec5ab";
  for (let i = 0; i < density.length; i += density.stride) {
    const x0 = density.data[i];
    const x1 = density.data[i + 1];
    const y = density.data[i + 2];
    const amount = density.data[i + 3];
    const barHeight = 2 + 9 * amount;
    context.globalAlpha = 0.26 + amount * 0.58;
    context.fillRect(x0, y - barHeight / 2, Math.max(1, x1 - x0 + 0.6), barHeight);
  }
  context.globalAlpha = 1;
  for (let i = 0; i < summaries.length; i += summaries.stride) {
    drawKey(summaries.data[i], summaries.data[i + 1], 3.4, 1, "#7f879d", 0);
  }
  for (let i = 0, m = 0; i < keys.length; i += keys.stride, m += ids.stride) {
    const flags = ids.data[m + 7];
    drawKey(keys.data[i], keys.data[i + 1], 5.0, ids.data[m + 6], trackColor(ids.data[m]), flags);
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

function drawClips() {
  const { clips, clip_data: info, clip_labels: labels, media_segments: media, media_segment_data: mediaInfo } = buffers;
  for (let i = 0, m = 0; i < clips.length; i += clips.stride, m += info.stride) {
    const x0 = clips.data[i];
    const x1 = clips.data[i + 1];
    const y = clips.data[i + 2] + 4;
    const h = clips.data[i + 3] - 8;
    const span = x1 - x0;
    if (span < 1 || h <= 0) continue;
    const clip = info.data[m + 2];
    const color = clip % clipColors.length;
    context.beginPath();
    context.roundRect(x0, y, span, h, 4);
    context.fillStyle = clipColors[color];
    context.fill();
    context.strokeStyle = clipEdges[color];
    context.lineWidth = 1;
    context.stroke();
    context.save();
    context.clip();
    const start = info.data[m + 6];
    const end = start + info.data[m + 7];
    context.lineWidth = 1;
    context.strokeStyle = clipEdges[color];
    context.globalAlpha = 0.82;
    context.beginPath();
    const center = y + h * 0.73;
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
        const amplitude = h * 0.24 * envelope * (0.25 + 0.75 * Math.abs(signal));
        const x = left + (right - left) * u;
        context.moveTo(x, center - amplitude);
        context.lineTo(x, center + amplitude);
      }
    }
    context.stroke();
    context.globalAlpha = 1;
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
      context.fillStyle = "#f0f2fc";
      context.font = `600 11px ${sans}`;
      context.textBaseline = "middle";
      context.fillText(text, labelLeft + 7, y + 7.5, labelSpan - (pingPong ? 75 : 13));
      if (pingPong) {
        context.fillStyle = "#a8dccf";
        context.font = `9px ${mono}`;
        context.fillText("PING-PONG", labelRight - 62, y + 7.5, 57);
      }
    }
    context.restore();
  }

  const { crossfades: fades, crossfade_data: fadeInfo } = buffers;
  for (let i = 0, m = 0; i < fades.length; i += fades.stride, m += fadeInfo.stride) {
    const x0 = fades.data[i];
    const x1 = fades.data[i + 1];
    const y = fades.data[i + 2] + 4;
    const h = fades.data[i + 3] - 8;
    if (x1 <= x0 || h <= 0) continue;
    context.fillStyle = "#1e1e36a0";
    context.fillRect(x0, y, x1 - x0, h);
    const top = y + 3;
    const bottom = y + h - 3;
    const smooth = fadeInfo.data[m + 4] === 1;
    const third = (x1 - x0) / 3;
    context.lineWidth = 1.25;
    context.strokeStyle = "#d6b9f7";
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
    const color = token ? "#" + token.toString(16).padStart(6, "0") : "#b8a8f3";
    const text = label(labels, info.data[m + 7], info.data[m + 8]);
    context.save();
    clipRect(0, rowTop, width, rowHeight);
    context.fillStyle = color;
    if (info.data[m + 6]) {
      const span = x1 - x0;
      const band = Math.min(16, rowHeight);
      const y = center - band * 0.5;
      context.globalAlpha = 0.16;
      context.fillRect(x0, y, span, band);
      context.globalAlpha = 1;
      context.fillRect(x0, y, span, 1);
      context.fillRect(x0, y, 2, band);
      context.fillRect(x1 - 1, y, 1, band);
      if (span >= 13) {
        context.fillStyle = "#eef1f9";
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
  const { m4_strips: strips, m4_points: points } = buffers;
  context.save();
  clipRect(0, top, width, height - top);
  const ticks = studio.value_axis_ticks(56);
  drawValueGrid(ticks);
  context.lineJoin = "round";
  context.lineCap = "round";
  for (let i = 0; i < strips.length; i += strips.stride) {
    context.strokeStyle = trackColor(strips.data[i]);
    context.beginPath();
    tracePoints(points, strips.data[i + 2], strips.data[i + 3]);
    context.globalAlpha = 0.13;
    context.lineWidth = 4;
    context.stroke();
    context.globalAlpha = 0.9;
    context.lineWidth = 1.15;
    context.stroke();
  }
  const spans = buffers.m4_spans;
  const ranges = buffers.curve_ranges;
  context.globalAlpha = 0.65;
  for (let r = 0; r < ranges.length; r += ranges.stride) {
    context.fillStyle = trackColor(ranges.data[r]);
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
  for (let i = 0, m = 0; i < keys.length; i += keys.stride, m += ids.stride) {
    drawKey(keys.data[i], keys.data[i + 1], 3.6, ids.data[m + 4], trackColor(ids.data[m]), 0);
  }
  context.restore();
  context.fillStyle = "#424453";
  context.fillRect(0, top, width, 1);
}

function drawValueGrid(ticks) {
  context.lineWidth = 1;
  for (let i = 0; i < ticks.length; i += 4) {
    const y = Math.floor(ticks[i + 1]) + 0.5;
    context.strokeStyle = ticks[i + 3] ? "#515a70" : "#2a2e3a";
    strokeLine(0, y, width, y);
  }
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
  context.font = "600 11px " + sans;
  function badge(text, right) {
    const metrics = context.measureText(text);
    const w = metrics.width + 12;
    const h = metrics.fontBoundingBoxAscent + metrics.fontBoundingBoxDescent + 6;
    return { text, x: right ? Math.max(0, width - w - 8) : 9, y: top + 8, w, h };
  }
  const axis = badge("VALUE AXIS", true);
  const title = badge("GRAPH EDITOR", false);
  const badges = title.x + title.w + 6 <= axis.x ? [title, axis] : [axis];
  for (const { text, x, y, w, h } of badges) {
    context.fillStyle = "#262c3a";
    context.fillRect(x, y, w, h);
    context.fillStyle = "#bfc7da";
    context.fillText(text, x + 6, y + h * 0.5);
  }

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
    if (x + w > width || y0 < top || y0 + h > height
        || badges.some(b => x < b.x + b.w && x + w > b.x && y0 < b.y + b.h && y0 + h > b.y)) return false;
    context.fillStyle = "#161922";
    context.fillRect(x, y0, w, h);
    context.fillStyle = zero ? "#d4dbef" : "#a8b0c2";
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
      context.strokeStyle = "#2a2e3a";
      // Keep the grid line clear of the label at the left.
      const text = formatAxisValue(middle, step / 10);
      strokeLine(13 + context.measureText(text).width, y, width, y);
    }
  }
}

// A selected segment list indexes the same static geometry as the base pass.
function drawCurveSegments(selected) {
  const { curve_lines: lines, curve_data: info, polyline_points: polyline } = buffers;
  const count = selected ? selected.length : lines.length / lines.stride;
  const p = lines.data;
  let lastTrack = -1;
  let lastCap;
  context.lineJoin = "round";
  context.lineWidth = selected ? 2.2 : 1.5;
  context.globalAlpha = selected ? 1 : 0.86;
  for (let n = 0; n < count; n++) {
    const index = selected ? selected.data[n] : n;
    const m = index * info.stride;
    const i = index * lines.stride;
    const track = info.data[m];
    const metadata = info.data[m + 3];
    const startFlags = metadata & 0xff;
    const endFlags = (metadata >>> 8) & 0xff;
    const origin = (metadata >>> 16) & 0xff;
    // Avoid extending clipped endpoints or jump connectors past their bounds.
    const cap = ((startFlags | endFlags) & 0x18) || (origin & 8) ? "butt" : "round";
    if (track !== lastTrack || cap !== lastCap) {
      if (lastTrack >= 0) context.stroke();
      context.strokeStyle = trackColor(track);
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
    context.strokeStyle = flags & 3 ? "#f6d1a5" : "#9e93a9";
    context.lineWidth = 1;
    context.setLineDash(tangentDash);
    strokeLine(handles.data[i], handles.data[i + 1], x, y);
    context.setLineDash(solid);
    context.fillStyle = "#1e1f2a";
    context.beginPath();
    context.arc(x, y, flags & 3 ? 3.4 : 2.6, 0, Math.PI * 2);
    context.fill();
    context.stroke();
  }
  highlightRecords(buffers.selected_dense_graph_keys, ids, 1, (index, flags) => {
    const i = index * keys.stride;
    const m = index * ids.stride;
    drawKey(keys.data[i], keys.data[i + 1], flags & 1 ? 5.5 : 3.6, ids.data[m + 4], trackColor(ids.data[m]), flags);
  });
}

function highlightRecords(selected, ids, kind, draw) {
  const hover = buffers.hover_target;
  const h = hover.data;
  const matchKind = hover.length && (h[0] === kind || (kind === 1 && h[0] === 2) || (kind === 3 && h[0] === 4));
  let hovered = -1;
  if (matchKind) {
    for (let i = 0; i < ids.length; i += ids.stride) {
      if (ids.data[i] !== h[1] || ids.data[i + 1] !== h[2]) continue;
      if (kind !== 6 && (ids.data[i + 2] !== h[3] || ids.data[i + 3] !== h[4])) continue;
      hovered = i / ids.stride;
      break;
    }
  }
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
    const { rows, keys_xy: keys, key_ids: ids, summary_keys: summaries, summary_selections: selected, clips, markers } = buffers;
    highlightRecords(buffers.selected_rows, buffers.row_data, 6, (index, flags) => {
      const i = index * rows.stride;
      context.fillStyle = flags & 1 ? "#ffae6a12" : "#ccddee0a";
      context.fillRect(0, rows.data[i], width, rows.data[i + 1]);
    });
    for (let i = 0; i < selected.length; i += selected.stride) {
      const j = selected.data[i] * summaries.stride;
      drawKey(summaries.data[j], summaries.data[j + 1], 4, 1, "#c5a981", selected.data[i + 1]);
    }
    highlightRecords(buffers.selected_dopesheet_keys, ids, 1, (index, flags) => {
      const i = index * keys.stride;
      const m = index * ids.stride;
      drawKey(keys.data[i], keys.data[i + 1], 6.5, ids.data[m + 6], trackColor(ids.data[m]), flags | ids.data[m + 7]);
    });
    context.strokeStyle = "#ffe1b2";
    context.lineWidth = 1.5;
    highlightRecords(buffers.selected_clips, buffers.clip_data, 3, index => {
      const i = index * clips.stride;
      const p = clips.data;
      context.beginPath();
      context.roundRect(p[i], p[i + 2] + 4, p[i + 1] - p[i], p[i + 3] - 8, 4);
      context.stroke();
    });
    highlightRecords(buffers.selected_markers, buffers.marker_data, 5, index => {
      const i = index * markers.stride;
      const p = markers.data;
      const row = buffers.marker_data.data[index * buffers.marker_data.stride];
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
    highlightRecords(buffers.selected_graph_keys, ids, 1, (index, flags) => {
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
  context.strokeStyle = "#f6bd75";
  context.lineWidth = 1.5;
  if (left === right || top === bottom) {
    strokeLine(left, top, right, bottom);
  } else {
    context.fillStyle = "#f6bd7510";
    context.fillRect(left, top, right - left, bottom - top);
    context.strokeRect(left, top, right - left, bottom - top);
  }
  context.setLineDash(guideDash);
  context.strokeStyle = "#ffdda4";
  strokeLine(pivot, top, pivot, bottom);
  context.setLineDash(solid);
  context.fillStyle = "#ffdda4";
  context.strokeStyle = "#372819";
  context.lineWidth = 1;
  for (const x of [left, right]) {
    for (const y of [top, bottom]) {
      context.fillRect(x - 3, y - 3, 6, 6);
      context.strokeRect(x - 3, y - 3, 6, 6);
    }
  }
  context.restore();
}

function drawOverlays(rulerHeight) {
  const { marquee_rect: marquee, snap_guides: guides, loop_range: loop, retime_cage: cage } = buffers;
  if (loop.length) {
    const left = loop.data[0];
    const span = loop.data[1] - left;
    context.fillStyle = "#382e48";
    context.fillRect(left, 0, span, 5);
    context.fillStyle = "#a285c6";
    context.fillRect(left, 0, span, 2);
  }
  if (cage.length) {
    drawCagePane(cage.data, 6, rulerHeight, studio.dopesheet_bottom_px());
    drawCagePane(cage.data, 3, studio.graph_top_px(), height);
  }
  if (marquee.length) {
    const [x0, y0, x1, y1] = marquee.data;
    context.fillStyle = "#89b2ff26";
    context.strokeStyle = "#a5c4fd";
    context.lineWidth = 1;
    context.fillRect(x0, y0, x1 - x0, y1 - y0);
    context.strokeRect(x0, y0, x1 - x0, y1 - y0);
  }
  context.strokeStyle = "#a5e8f5";
  context.lineWidth = 1;
  context.setLineDash(guideDash);
  for (let i = 0; i < guides.length; i++) strokeLine(guides.data[i], rulerHeight, guides.data[i], height);
  context.setLineDash(solid);
  const x = studio.playhead_x_px();
  if (x < 0 || x > width) return;
  context.strokeStyle = "#f5b977";
  strokeLine(Math.floor(x) + 0.5, rulerHeight - 8, Math.floor(x) + 0.5, height);
  context.fillStyle = "#f5b977";
  context.beginPath();
  context.moveTo(x - 5, rulerHeight - 12);
  context.lineTo(x + 5, rulerHeight - 12);
  context.lineTo(x + 5, rulerHeight - 7);
  context.lineTo(x, rulerHeight - 2);
  context.lineTo(x - 5, rulerHeight - 7);
  context.closePath();
  context.fill();
}

function drawStatic() {
  const rulerHeight = studio.ruler_height_px();
  const sheetBottom = studio.dopesheet_bottom_px();
  const graphTop = studio.graph_top_px();
  context.setTransform(canvas.width / width, 0, 0, canvas.height / height, 0, 0);
  context.fillStyle = "#181b24";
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
    if (fresh || rows !== lastRowsRev || selection !== lastSelectionRev) updateTracks(stats.rows);
    const staticChanged = fresh || content !== lastStaticRev;
    const interactionChanged = staticChanged || interaction !== lastInteractionRev;
    if (staticChanged) drawStatic();
    else if (interactionChanged || overlay !== lastOverlayRev || playhead !== lastPlayheadRev) {
      context.resetTransform();
      context.drawImage(interactionChanged ? staticCanvas : interactionCanvas, 0, 0);
      context.setTransform(canvas.width / width, 0, 0, canvas.height / height, 0, 0);
    }
    if (interactionChanged) drawInteraction(studio.ruler_height_px());
    if (interactionChanged || overlay !== lastOverlayRev || playhead !== lastPlayheadRev) {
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
  } catch (error) {
    fullResyncRequired = true;
    throw error;
  } finally {
    stats?.free();
  }
}

function makeTrackRow() {
  const row = document.createElement("button");
  row.type = "button";
  row.className = "track-row";
  const icon = document.createElement("span");
  icon.className = "track-icon";
  icon.setAttribute("aria-hidden", "true");
  const name = document.createElement("span");
  name.className = "track-name";
  const count = document.createElement("span");
  count.className = "track-count";
  row.append(icon, name, count);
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
    const name = label(names, info.data[m + 6], info.data[m + 7]);
    const size = kind === 0 ? "" : integers.format(info.data[m + 5]);
    node.hidden = false;
    node.style.top = `${rows.data[i] - top}px`;
    node.style.height = `${rows.data[i + 1]}px`;
    node.style.setProperty("--depth", Math.min(8, info.data[m + 2]));
    node.style.setProperty("--track-color", trackColor(index));
    node.dataset.track = index;
    node.dataset.generation = info.data[m + 1];
    node.dataset.kind = kind;
    node.dataset.odd = Boolean(buffers.row_indices.data[row] % 2);
    const pressed = selected < buffers.selected_rows.length && buffers.selected_rows.data[selected] === row;
    node.setAttribute("aria-pressed", pressed);
    if (pressed) selected++;
    if (node.children[1].textContent !== name) node.children[1].textContent = name;
    if (node.children[2].textContent !== size) node.children[2].textContent = size;
    node.title = name;
  }
  for (let row = count; row < tracks.children.length && !tracks.children[row].hidden; row++) {
    tracks.children[row].hidden = true;
  }
}

function updateToolbar(stats, refresh) {
  if (refresh || playing !== stats.is_playing) {
    playing = stats.is_playing;
    element("play").setAttribute("aria-pressed", playing);
    element("play-label").textContent = playing ? "Pause" : "Play";
  }
  element("playhead").textContent = stats.playhead_readout;
  element("rebuild-time").textContent = `Rebuild: ${(stats.rebuild_us / 1000).toFixed(2)} ms`;
  if (!refresh) return;
  element("loop").setAttribute("aria-pressed", studio.loop_enabled());
  element("retime").setAttribute("aria-pressed", studio.retime_cage_enabled());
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

// Read the effect even on rejection, before another studio call can replace it.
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
        // The browser can retire a pointer before capture is established.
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

function perform(action, pointerId) {
  try {
    mutate(action, pointerId);
    status();
    return true;
  } catch (error) {
    status(error);
    return false;
  } finally {
    dirty = true;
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
  dirty = true;
}

function frame(now) {
  try {
    if (dpr !== window.devicePixelRatio) resize();
    if (playing && lastFrame) mutate(() => studio.step_playback(Math.min(Math.max(0, (now - lastFrame) / 1000), 0.1)));
    if (dirty || playing || fullResyncRequired) {
      if (pointer === null && lastPointer) sampleHover(lastPointer);
      renderSnapshot();
      dirty = false;
    }
  } catch (error) {
    dirty = false;
    playing = false;
    status(error);
  }
  lastFrame = now;
  if (!fpsStart) fpsStart = now;
  fpsFrames++;
  if (now - fpsStart >= 500) {
    element("fps").textContent = `${Math.round(fpsFrames * 1000 / (now - fpsStart))} FPS`;
    fpsStart = now;
    fpsFrames = 0;
  }
  requestAnimationFrame(frame);
}

function control(event) {
  return event.ctrlKey || event.metaKey;
}

function wheelFactor(event) {
  return event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? height : 1;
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
    dirty = mutate(() => studio.cancel_interaction()) || dirty;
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
  canvas.addEventListener("pointermove", (event) => {
    if (pointer !== null && pointer !== event.pointerId) return;
    const sample = rememberPointer(event);
    if (pointer === event.pointerId && (event.buttons & capturedMask) === 0) {
      // Pointer Events reports intermediate chord changes as moves.
      finishPointer(sample);
      return;
    }
    try {
      if (pointer === null) {
        dirty = sampleHover(sample) || dirty;
      } else {
        const [x, y] = canvasPoint(sample);
        dirty = mutate(() => studio.pointer_move(x, y, sample.shift, sample.ctrl, sample.alt)) || dirty;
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
    perform(() => studio.wheel(x, y, event.deltaX * factor, event.deltaY * factor, sample.shift, sample.ctrl, sample.alt));
  }, { passive: false });
  window.addEventListener("blur", cancelPointer);
  window.addEventListener("keydown", (event) => {
    if (event.target.matches?.("input, select, textarea, [contenteditable]")) return;
    if (event.repeat && !repeatingKeys.has(event.code)) return;
    if (event.code === "Space" && event.target.matches?.("button")) return;
    if (event.code === "Escape" && pointer !== null) {
      cancelPointer();
      event.preventDefault();
      return;
    }
    try {
      if (mutate(() => studio.key_down(event.code, event.shiftKey, control(event), event.altKey))) {
        event.preventDefault();
        dirty = true;
        status();
      }
    } catch (error) {
      event.preventDefault();
      dirty = true;
      status(error);
    }
  });
}

function syncTimebase() {
  // The waveform's frequencies have a common one-second period.
  sourcePeriod = studio.ticks_per_second() << 64n;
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

  const modeButtons = element("view-modes").querySelectorAll("button");
  for (const button of modeButtons) {
    button.addEventListener("click", () => {
      if (perform(() => studio.set_view_mode(Number(button.dataset.mode)))) {
        for (const option of modeButtons) option.setAttribute("aria-pressed", option === button);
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
    if (row) perform(() => studio.select_track(Number(row.dataset.track), Number(row.dataset.generation), event.shiftKey, control(event)));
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

async function start() {
  try {
    if (!context || !staticContext || !interactionContext) throw new Error("A Canvas2D context is required.");
    const { default: init, WasmStudio } = await import("./pkg/dopesheet_wasm.js");
    await init();
    if (typeof WasmStudio.new_studio_demo === "function") {
      studio = WasmStudio.new_studio_demo(canvas.clientWidth, canvas.clientHeight);
    } else {
      studio = new WasmStudio(canvas.clientWidth, canvas.clientHeight);
      // Empty workspaces start in Dope Sheet view with a seconds ruler.
      for (const button of element("view-modes").querySelectorAll("button")) {
        button.setAttribute("aria-pressed", button.dataset.mode === "0");
      }
      element("ruler-mode").value = "0";
    }
    prepareBuffers();
    syncTimebase();
    resize();
    bindCanvas();
    bindControls();
    new ResizeObserver(resize).observe(canvas);
    element("loading").hidden = true;
    for (const id of ["toolbar", "track-controls"]) element(id).disabled = false;
    requestAnimationFrame(frame);
  } catch (error) {
    element("loading").textContent = "Could not start the studio. See README.md to build the WASM package and serve this directory over HTTP.";
    status(error);
  }
}

start();
