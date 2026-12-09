const element = (id) => document.getElementById(id);
const canvas = element("timeline");
const context = canvas.getContext("2d", { alpha: false });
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

const layouts = {
  rows: Float32Array, row_data: Uint32Array, track_names: Uint8Array,
  keys_xy: Float32Array, key_ids: Uint32Array,
  summary_keys: Float32Array, summary_data: Uint32Array, density_spans: Float32Array,
  curve_lines: Float32Array, curve_data: Uint32Array, polyline_points: Float32Array,
  m4_strips: Uint32Array, m4_points: Float32Array,
  graph_keys: Float32Array, graph_key_ids: Uint32Array,
  tangent_handles: Float32Array, tangent_data: Uint32Array,
  clips: Float32Array, clip_data: Uint32Array, clip_labels: Uint8Array,
  media_segments: Float32Array, media_segment_data: Uint32Array,
  crossfades: Float32Array, crossfade_data: Uint32Array,
  markers: Float32Array, marker_data: Uint32Array, marker_labels: Uint8Array,
  ruler_ticks: Float32Array, ruler_data: Uint32Array, ruler_labels: Uint8Array,
  playhead_x: Float32Array, loop_range: Float32Array, snap_guides: Float32Array, marquee_rect: Float32Array,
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
let pointerButton = -1;
let lastFrame = 0;
let fpsStart = 0;
let fpsFrames = 0;
let sourcePeriod = 1n;
let sourceUnitsPerSecond = 1;

function prepareBuffers() {
  for (const [name, ArrayType] of Object.entries(layouts)) {
    buffers[name] = {
      data: new ArrayType(0),
      length: 0,
      stride: studio[`${name}_stride`](),
      readLength: studio[`${name}_len`].bind(studio),
      copy: studio[`copy_${name}_into`].bind(studio),
    };
    bufferList.push(buffers[name]);
  }
}

function ensureCapacity(data, needed) {
  return needed > data.length
    ? new data.constructor(Math.max(needed, data.length * 2, 32))
    : data;
}

function pullBuffers() {
  for (const buffer of bufferList) {
    const needed = buffer.readLength();
    buffer.data = ensureCapacity(buffer.data, needed);
    buffer.length = needed ? buffer.copy(buffer.data) : 0;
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
  const { rows, row_data: info } = buffers;
  context.save();
  clipRect(0, top, width, bottom - top);
  for (let i = 0, m = 0; i < rows.length; i += rows.stride, m += info.stride) {
    const y = rows.data[i];
    const h = rows.data[i + 1];
    const flags = info.data[m + 4];
    const group = info.data[m + 3] === 0;
    context.fillStyle = flags & 1 ? "#2a2530" : group ? "#232631" : m / info.stride % 2 ? "#1b1e27" : "#1f222c";
    context.fillRect(0, y, width, h);
    context.fillStyle = "#30333d";
    context.fillRect(0, y + h - 1, width, 1);
  }
  context.restore();
}

function drawRuler(top) {
  const { ruler_ticks: ticks, ruler_data: info, ruler_labels: labels, loop_range: loop } = buffers;
  context.fillStyle = "#222530";
  context.fillRect(0, 0, width, top);
  if (loop.length) {
    const left = loop.data[0];
    const span = loop.data[1] - left;
    context.fillStyle = "#382e48";
    context.fillRect(left, 0, span, 5);
    context.fillStyle = "#a285c6";
    context.fillRect(left, 0, span, 2);
  }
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
  const { density_spans: density, summary_keys: summaries, summary_data: summaryInfo, keys_xy: keys, key_ids: ids } = buffers;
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
  for (let i = 0, m = 0; i < summaries.length; i += summaries.stride, m += summaryInfo.stride) {
    const flags = summaryInfo.data[m + 5] & 1;
    drawKey(summaries.data[i], summaries.data[i + 1], 3.4, 1, "#7f879d", flags);
  }
  for (let i = 0, m = 0; i < keys.length; i += keys.stride, m += ids.stride) {
    const flags = ids.data[m + 7];
    drawKey(keys.data[i], keys.data[i + 1], flags & 1 ? 6.5 : 5.0, ids.data[m + 6], trackColor(ids.data[m]), flags);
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
    const flags = info.data[m + 5];
    context.beginPath();
    context.roundRect(x0, y, span, h, 4);
    context.fillStyle = clipColors[color];
    context.fill();
    context.strokeStyle = flags & 3 ? "#e2e9fa" : clipEdges[color];
    context.lineWidth = flags & 1 ? 1.5 : 1;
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
  const { markers, marker_data: info, marker_labels: labels } = buffers;
  for (let i = 0, m = 0; i < markers.length; i += markers.stride, m += info.stride) {
    const x0 = markers.data[i];
    const x1 = markers.data[i + 1];
    const y = markers.data[i + 2] + 8;
    const token = info.data[m + 4] & 0xffffff;
    const color = token ? `#${token.toString(16).padStart(6, "0")}` : "#b8a8f3";
    const text = label(labels, info.data[m + 7], info.data[m + 8]);
    context.fillStyle = color;
    if (info.data[m + 6]) {
      const span = x1 - x0;
      context.globalAlpha = 0.16;
      context.fillRect(x0, y, span, 16);
      context.globalAlpha = 1;
      context.fillRect(x0, y, span, 1);
      context.fillRect(x0, y, 2, 16);
      context.fillRect(x1 - 1, y, 1, 16);
      if (span < 13) continue;
      context.font = `11px ${sans}`;
      context.textBaseline = "middle";
      context.fillText(text, x0 + 6, y + 8, span - 12);
    } else {
      context.beginPath();
      context.moveTo(x0 - 4, y);
      context.lineTo(x0 + 4, y);
      context.lineTo(x0 + 4, y + 8);
      context.lineTo(x0, y + 13);
      context.lineTo(x0 - 4, y + 8);
      context.closePath();
      context.fill();
      const next = i + markers.stride;
      const labelEnd = next < markers.length && markers.data[next + 2] === markers.data[i + 2]
        ? markers.data[next] - 6 : width;
      const labelWidth = labelEnd - x0 - 8;
      if (labelWidth > 23) {
        context.font = `11px ${sans}`;
        context.textBaseline = "middle";
        context.fillText(text, x0 + 8, y + 6, labelWidth);
      }
    }
    if (info.data[m + 5]) {
      context.fillStyle = "#f8e6fa";
      context.fillRect(x0 - 2, y + 18, Math.max(4, x1 - x0), 1);
    }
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
  const { m4_strips: strips, m4_points: points, curve_lines: lines, curve_data: info, polyline_points: polyline } = buffers;
  context.save();
  clipRect(0, top, width, height - top);
  drawValueGrid(top);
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
  // Adjacent primitives with the same style share one Canvas path.
  let lastTrack = -1;
  let lastSelected = -1;
  for (let i = 0, m = 0; i < lines.length; i += lines.stride, m += info.stride) {
    const track = info.data[m];
    const selected = info.data[m + 3];
    if (track !== lastTrack || selected !== lastSelected) {
      if (lastTrack >= 0) context.stroke();
      context.strokeStyle = trackColor(track);
      context.lineWidth = selected ? 2.2 : 1.5;
      context.globalAlpha = selected ? 1 : 0.86;
      context.beginPath();
      lastTrack = track;
      lastSelected = selected;
    }
    const kind = info.data[m + 2];
    if (kind === 3) {
      tracePoints(polyline, info.data[m + 4], info.data[m + 5]);
    } else {
      const p = lines.data;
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
  drawGraphKeys();
  context.restore();
  context.fillStyle = "#424453";
  context.fillRect(0, top, width, 1);
}

function drawValueGrid(top) {
  const min = studio.graph_value_min();
  const max = studio.graph_value_max();
  const span = max - min;
  const intervals = Math.max(2, Math.min(7, Math.floor((height - top) / 46)));
  const base = 10 ** Math.floor(Math.log10(span / intervals));
  const approx = span / intervals / base;
  const step = (approx <= 1 ? 1 : approx <= 2 ? 2 : approx <= 5 ? 5 : 10) * base;
  context.lineWidth = 1;
  context.font = `10px ${mono}`;
  context.textBaseline = "middle";
  if (Number.isFinite(step) && step > 0) {
    const start = Math.floor(max / step);
    for (let i = 0; i <= intervals + 2; i++) {
      const value = (start - i) * step;
      const y = Math.floor(top + (max - value) / span * (height - top)) + 0.5;
      if (y < top + 27 || y > height - 8) continue;
      context.strokeStyle = value === 0 ? "#414757" : "#2a2e3a";
      strokeLine(0, y, width, y);
      context.fillStyle = "#161922";
      context.fillRect(5, y - 6, 49, 12);
      context.fillStyle = "#a8b0c2";
      const text = step < 0.01 || Math.abs(value) >= 10000 ? value.toExponential(1) : Number(value.toFixed(2)).toString();
      context.fillText(text, 9, y, 42);
    }
  }
  context.font = `600 11px ${sans}`;
  context.fillStyle = "#bfc7da";
  context.fillText("Graph Editor", 10, top + 15);
}

function drawGraphKeys() {
  const { graph_keys: keys, graph_key_ids: ids, tangent_handles: handles, tangent_data: info } = buffers;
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
  for (let i = 0, m = 0; i < keys.length; i += keys.stride, m += ids.stride) {
    const flags = ids.data[m + 5];
    drawKey(keys.data[i], keys.data[i + 1], flags & 1 ? 5.5 : 3.6, ids.data[m + 4], trackColor(ids.data[m]), flags);
  }
}

function drawOverlays(rulerHeight) {
  const { marquee_rect: marquee, snap_guides: guides } = buffers;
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
  const x = buffers.playhead_x.data[0];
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

function draw() {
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
  drawOverlays(rulerHeight);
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
    node.setAttribute("aria-pressed", Boolean(info.data[m + 4] & 1));
    if (node.children[1].textContent !== name) node.children[1].textContent = name;
    if (node.children[2].textContent !== size) node.children[2].textContent = size;
    node.title = name;
  }
  for (let row = count; row < tracks.children.length && !tracks.children[row].hidden; row++) {
    tracks.children[row].hidden = true;
  }
}

function updateToolbar(stats) {
  playing = stats.is_playing;
  element("play").setAttribute("aria-pressed", playing);
  element("play-label").textContent = playing ? "Pause" : "Play";
  element("loop").setAttribute("aria-pressed", studio.loop_enabled());
  element("playhead").textContent = stats.playhead_readout;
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
  element("rebuild-time").textContent = `Rebuild: ${(stats.rebuild_us / 1000).toFixed(2)} ms`;
}

function status(error) {
  const node = element("status");
  node.hidden = !error;
  node.textContent = error ? error.message ?? String(error) : "";
}

function perform(action) {
  try {
    action();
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
  studio.resize(width, height);
  dirty = true;
}

function frame(now) {
  try {
    if (dpr !== window.devicePixelRatio) resize();
    if (playing && lastFrame) studio.step_playback(Math.min(Math.max(0, (now - lastFrame) / 1000), 0.1));
    if (dirty || playing) {
      dirty = false;
      const stats = studio.rebuild_snapshot();
      try {
        pullBuffers();
        updateTracks(stats.rows);
        updateToolbar(stats);
        draw();
      } finally {
        stats.free();
      }
    }
  } catch (error) {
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

function cancelPointer() {
  const captured = pointer;
  pointer = null;
  pointerButton = -1;
  try {
    dirty = studio.cancel_interaction() || dirty;
    canvas.style.cursor = "default";
  } catch (error) {
    status(error);
  }
  if (captured !== null && canvas.hasPointerCapture(captured)) canvas.releasePointerCapture(captured);
}

function bindCanvas() {
  canvas.addEventListener("contextmenu", (event) => event.preventDefault());
  canvas.addEventListener("pointerdown", (event) => {
    if (pointer !== null || (event.button !== 0 && event.button !== 1)) return;
    event.preventDefault();
    canvas.focus({ preventScroll: true });
    const rect = canvas.getBoundingClientRect();
    perform(() => {
      if (studio.pointer_down(event.clientX - rect.left, event.clientY - rect.top, event.button, event.shiftKey, control(event), event.altKey)) {
        pointer = event.pointerId;
        pointerButton = event.button;
        canvas.setPointerCapture(pointer);
      }
      canvas.style.cursor = studio.cursor();
    });
  });
  canvas.addEventListener("pointermove", (event) => {
    if (pointer !== null && pointer !== event.pointerId) return;
    const rect = canvas.getBoundingClientRect();
    try {
      dirty = studio.pointer_move(event.clientX - rect.left, event.clientY - rect.top, event.shiftKey, control(event), event.altKey) || dirty;
      canvas.style.cursor = studio.cursor();
    } catch (error) {
      cancelPointer();
      status(error);
    }
  });
  canvas.addEventListener("pointerup", (event) => {
    if (pointer !== event.pointerId || pointerButton !== event.button) return;
    pointer = null;
    pointerButton = -1;
    const rect = canvas.getBoundingClientRect();
    perform(() => {
      studio.pointer_up(event.clientX - rect.left, event.clientY - rect.top, event.button, event.shiftKey, control(event), event.altKey);
      canvas.style.cursor = studio.cursor();
    });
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
    const rect = canvas.getBoundingClientRect();
    const factor = wheelFactor(event);
    perform(() => studio.wheel(event.clientX - rect.left, event.clientY - rect.top, event.deltaX * factor, event.deltaY * factor, event.shiftKey, control(event), event.altKey));
  }, { passive: false });
  window.addEventListener("blur", cancelPointer);
  window.addEventListener("keydown", (event) => {
    if (event.target.matches?.("input, select, textarea, [contenteditable]")) return;
    if (event.code === "Space" && (event.repeat || event.target.matches?.("button"))) return;
    if (event.code === "Escape" && pointer !== null) {
      cancelPointer();
      event.preventDefault();
      return;
    }
    try {
      if (studio.key_down(event.code, event.shiftKey, control(event), event.altKey)) {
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
    if (!context) throw new Error("A Canvas2D context is required.");
    const { default: init, WasmStudio } = await import("./pkg/dopesheet_wasm.js");
    await init();
    studio = WasmStudio.new_studio_demo(canvas.clientWidth, canvas.clientHeight);
    prepareBuffers();
    syncTimebase();
    resize();
    bindCanvas();
    bindControls();
    new ResizeObserver(resize).observe(canvas);
    element("loading").hidden = true;
    for (const id of ["toolbar", "file-controls", "track-controls"]) element(id).disabled = false;
    requestAnimationFrame(frame);
  } catch (error) {
    element("loading").textContent = "Could not start the studio. See README.md to build the WASM package and serve this directory over HTTP.";
    status(error);
  }
}

start();
