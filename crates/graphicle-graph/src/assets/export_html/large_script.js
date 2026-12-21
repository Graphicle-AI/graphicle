// Canvas renderer for large graphs (Graphify 0.9.121, 03340395 and
// f6d6924d; community sidebar order 0.9.124, ccb36413): decodes the
// embedded binary payload and draws it on Canvas 2D without a force
// simulation.
(async function () {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const root = document.documentElement;
  const startedAt = performance.now();
  const canvas = $('graph-canvas');
  const overlay = $('overlay-canvas');
  const loading = $('loading');
  if (!canvas || !overlay) return;
  const ctx = canvas.getContext && canvas.getContext('2d');
  const octx = overlay.getContext && overlay.getContext('2d');
  if (!ctx || !octx) {
    if (loading) loading.textContent = 'Canvas 2D is not supported in this browser.';
    return;
  }

  function fail(err) {
    console.error(err);
    if (loading) {
      loading.classList.remove('hidden');
      loading.textContent = 'Could not load the graph: ' + (err && err.message ? err.message : err);
    }
  }

  function decodeBase64(text) {
    const bin = atob(text);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return bytes.buffer;
  }

  // Let the loading overlay paint before the synchronous base64 decode.
  // The timeout is a fallback for background tabs / headless captures where
  // requestAnimationFrame can be throttled; it also keeps the decoder from
  // hanging forever when a frame callback never arrives.
  await new Promise((resolve) => {
    let done = false;
    const finish = () => { if (!done) { done = true; resolve(); } };
    requestAnimationFrame(() => requestAnimationFrame(finish));
    setTimeout(finish, 50);
  });

  if (loading) loading.textContent = 'Decoding graph payload…';

  const meta = JSON.parse($('graphicle-meta').textContent);
  const buffer = decodeBase64($('graphicle-payload').textContent.trim());
  const head = new DataView(buffer);
  const magic = new TextDecoder().decode(new Uint8Array(buffer, 0, 4));
  if (magic !== 'GFY1') throw new Error('bad payload magic');
  const n = head.getUint32(4, true);
  const m = head.getUint32(8, true);
  if (n !== meta.node_count || m !== meta.edge_count) throw new Error('payload count mismatch');

  const S = meta.sections;
  // The payload is little-endian. Typed arrays read in the host's byte
  // order, so on a big-endian host each section is copied through a
  // DataView instead.
  const littleEndian = new Uint8Array(new Uint16Array([1]).buffer)[0] === 1;
  const section = (Type, offset, count, getter) => {
    if (littleEndian) return new Type(buffer, offset, count);
    const out = new Type(count);
    const step = Type.BYTES_PER_ELEMENT;
    for (let k = 0; k < count; k++) out[k] = head[getter](offset + k * step, true);
    return out;
  };
  const pos = section(Float32Array, S.positions, n * 2, 'getFloat32');
  const community = section(Uint32Array, S.community, n, 'getUint32');
  const degree = section(Uint32Array, S.degree, n, 'getUint32');
  const sourceIds = section(Uint32Array, S.source, n, 'getUint32');
  const fileTypeIds = section(Uint16Array, S.file_type, n, 'getUint16');
  const learning = new Uint8Array(buffer, S.learning, n);
  const labelOffsets = section(Uint32Array, S.label_offsets, n + 1, 'getUint32');
  const labelBytes = new Uint8Array(buffer, S.label_blob, meta.label_blob_len);
  const edgeSrc = section(Uint32Array, S.edge_src, m, 'getUint32');
  const edgeTgt = section(Uint32Array, S.edge_tgt, m, 'getUint32');
  const edgeRelation = section(Uint16Array, S.edge_relation, m, 'getUint16');
  const edgeConfidence = new Uint8Array(buffer, S.edge_confidence, m);

  const decoder = new TextDecoder();
  const labels = new Array(n);
  const lowerLabels = new Array(n);
  for (let i = 0; i < n; i++) {
    const label = decoder.decode(labelBytes.subarray(labelOffsets[i], labelOffsets[i + 1]));
    labels[i] = label;
    lowerLabels[i] = label.toLowerCase();
  }
  if (loading) loading.textContent = 'Building spatial index…';

  const sources = meta.sources || [''];
  const fileTypes = meta.file_types || [''];
  const relations = meta.relations || [''];
  const legend = meta.legend || [];
  const colorByCid = new Map();
  const nameByCid = new Map();
  for (const item of legend) {
    colorByCid.set(item.cid, item.color);
    nameByCid.set(item.cid, item.label);
  }

  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  let maxDeg = 1;
  for (let i = 0; i < n; i++) {
    const x = pos[i * 2], y = pos[i * 2 + 1];
    if (x < minX) minX = x;
    if (x > maxX) maxX = x;
    if (y < minY) minY = y;
    if (y > maxY) maxY = y;
    if (degree[i] > maxDeg) maxDeg = degree[i];
  }
  if (!Number.isFinite(minX)) { minX = minY = 0; maxX = maxY = 1; }

  const membersByCommunity = new Map();
  for (let i = 0; i < n; i++) {
    const cid = community[i];
    let members = membersByCommunity.get(cid);
    if (!members) { members = []; membersByCommunity.set(cid, members); }
    members.push(i);
  }

  // Community centres, used for the low-zoom labels.
  const centerX = new Map();
  const centerY = new Map();
  const centerN = new Map();
  for (let i = 0; i < n; i++) {
    const cid = community[i];
    centerX.set(cid, (centerX.get(cid) || 0) + pos[i * 2]);
    centerY.set(cid, (centerY.get(cid) || 0) + pos[i * 2 + 1]);
    centerN.set(cid, (centerN.get(cid) || 0) + 1);
  }
  for (const cid of centerX.keys()) {
    centerX.set(cid, centerX.get(cid) / centerN.get(cid));
    centerY.set(cid, centerY.get(cid) / centerN.get(cid));
  }

  // Adjacency list for the inspector.  Store edge indices so each neighbor
  // can be shown with its relation (and direction) without a second lookup.
  const adj = new Array(n);
  for (let i = 0; i < n; i++) adj[i] = [];
  for (let e = 0; e < m; e++) {
    const a = edgeSrc[e], b = edgeTgt[e];
    adj[a].push(e);
    if (b !== a) adj[b].push(e);
  }

  // Spatial grid for hover/click.  Cell size is in world units; at fit the
  // query is 3x3 cells, at deep zoom 1 cell.
  const GRID = 48;
  const grid = new Map();
  const cellKey = (x, y) => x + ',' + y;
  for (let i = 0; i < n; i++) {
    const gx = Math.floor(pos[i * 2] / GRID);
    const gy = Math.floor(pos[i * 2 + 1] / GRID);
    const key = cellKey(gx, gy);
    let bucket = grid.get(key);
    if (!bucket) { bucket = []; grid.set(key, bucket); }
    bucket.push(i);
  }

  const topNodes = Array.from({ length: n }, (_, i) => i)
    .sort((a, b) => (degree[b] - degree[a]) || (a - b));

  const camera = { x: (minX + maxX) / 2, y: (minY + maxY) / 2, scale: 1 };
  let dpr = 1;
  let fitted = false;
  let hovered = -1;
  let selected = -1;
  let showEdges = true;
  let showLabels = true;
  const hiddenCommunities = new Set();

  const TAU = Math.PI * 2;
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));

  function screenX(x) {
    return (x - camera.x) * camera.scale + canvas.clientWidth / 2;
  }
  function screenY(y) {
    return (y - camera.y) * camera.scale + canvas.clientHeight / 2;
  }
  function worldX(sx) {
    return (sx - canvas.clientWidth / 2) / camera.scale + camera.x;
  }
  function worldY(sy) {
    return (sy - canvas.clientHeight / 2) / camera.scale + camera.y;
  }

  function theme() {
    const light = root.getAttribute('data-theme') === 'light';
    return light
      ? {
          bg: '#ffffff',
          label: '#222222',
          edgeStrong: 'rgba(70, 80, 100, 0.42)',
          edgeWeak: 'rgba(70, 80, 100, 0.16)',
          ring: '#111111',
        }
      : {
          bg: '#0f0f1a',
          label: '#e0e0e0',
          edgeStrong: 'rgba(200, 210, 240, 0.42)',
          edgeWeak: 'rgba(190, 200, 230, 0.16)',
          ring: '#ffffff',
        };
  }

  function nodeRadius(i) {
    const z = clamp(camera.scale, 0.25, 3.0);
    const base = 1.2 + 3.8 * Math.sqrt(degree[i] / maxDeg);
    return clamp(base * z, 1.3, 9.0);
  }

  function resize() {
    const w = canvas.clientWidth;
    const h = canvas.clientHeight;
    if (!w || !h) { setTimeout(resize, 50); return; }
    dpr = window.devicePixelRatio || 1;
    for (const c of [canvas, overlay]) {
      c.width = Math.max(1, Math.round(w * dpr));
      c.height = Math.max(1, Math.round(h * dpr));
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    octx.setTransform(dpr, 0, 0, dpr, 0, 0);
    if (!fitted) fit(); else requestDraw();
  }

  function fit() {
    const w = canvas.clientWidth;
    const h = canvas.clientHeight;
    if (!w || !h) return;
    const pad = 64;
    const spanX = Math.max(1, maxX - minX);
    const spanY = Math.max(1, maxY - minY);
    camera.scale = clamp(Math.min((w - pad * 2) / spanX, (h - pad * 2) / spanY), 0.002, 8);
    camera.x = (minX + maxX) / 2;
    camera.y = (minY + maxY) / 2;
    fitted = true;
    requestDraw();
  }

  let rafPending = false;
  function requestDraw() {
    if (rafPending) return;
    rafPending = true;
    let done = false;
    const run = () => {
      if (done) return;
      done = true;
      rafPending = false;
      draw();
    };
    // rAF keeps interaction frames aligned; the timeout is the headless /
    // background-tab fallback so the first paint always lands.
    requestAnimationFrame(run);
    setTimeout(run, 30);
  }

  function drawEdges(t) {
    const w = canvas.clientWidth;
    const h = canvas.clientHeight;
    const margin = 48;
    const scale = camera.scale;
    const minWorldX = worldX(-margin);
    const maxWorldX = worldX(w + margin);
    const minWorldY = worldY(-margin);
    const maxWorldY = worldY(h + margin);
    // Low zoom: only cross-community edges.  At 25k nodes this is the
    // difference between ~4k and ~50k line segments per frame.  Requiring a
    // little more zoom before drawing intra-community edges keeps the overview
    // readable instead of turning it into a white mesh.
    const allEdges = scale >= 0.75 || membersByCommunity.size <= 2;
    // Overview: sample the cross-community edges.  Once the user zooms in
    // past the threshold, every edge in the viewport is drawn.
    const sample = allEdges ? 1 : Math.max(1, Math.round(m / 12000));

    for (let pass = 0; pass < 2; pass++) {
      ctx.beginPath();
      let drawn = 0;
      for (let e = 0; e < m; e++) {
        if (sample > 1 && (e % sample) !== 0) continue;
        const conf = edgeConfidence[e];
        const extracted = conf === 0;
        if ((pass === 0) !== extracted) continue;
        const a = edgeSrc[e], b = edgeTgt[e];
        if (hiddenCommunities.size &&
            (hiddenCommunities.has(community[a]) || hiddenCommunities.has(community[b]))) continue;
        if (!allEdges && community[a] === community[b]) continue;
        const ax = pos[a * 2], ay = pos[a * 2 + 1];
        const bx = pos[b * 2], by = pos[b * 2 + 1];
        if ((ax < minWorldX && bx < minWorldX) || (ax > maxWorldX && bx > maxWorldX) ||
            (ay < minWorldY && by < minWorldY) || (ay > maxWorldY && by > maxWorldY)) continue;
        ctx.moveTo(screenX(ax), screenY(ay));
        ctx.lineTo(screenX(bx), screenY(by));
        drawn++;
      }
      ctx.strokeStyle = pass === 0 ? t.edgeStrong : t.edgeWeak;
      ctx.globalAlpha = scale < 0.75 ? 0.6 : 1;
      ctx.lineWidth = pass === 0
        ? clamp(scale * 0.45, 0.45, 1.2)
        : clamp(scale * 0.3, 0.35, 0.9);
      if (drawn) ctx.stroke();
    }
    ctx.globalAlpha = 1;
  }

  function drawNodes(t) {
    const w = canvas.clientWidth;
    const h = canvas.clientHeight;
    const minWorldX = worldX(-20);
    const maxWorldX = worldX(w + 20);
    const minWorldY = worldY(-20);
    const maxWorldY = worldY(h + 20);
    const z = clamp(camera.scale, 0.25, 3);

    for (const [cid, members] of membersByCommunity) {
      if (hiddenCommunities.has(cid)) continue;
      ctx.fillStyle = colorByCid.get(cid) || '#888888';
      ctx.beginPath();
      for (const i of members) {
        const x = pos[i * 2], y = pos[i * 2 + 1];
        if (x < minWorldX || x > maxWorldX || y < minWorldY || y > maxWorldY) continue;
        const sx = screenX(x), sy = screenY(y);
        const r = nodeRadius(i);
        if (r <= 1.7) {
          ctx.rect(sx - r, sy - r, r * 2, r * 2);
        } else {
          ctx.moveTo(sx + r, sy);
          ctx.arc(sx, sy, r, 0, TAU);
        }
      }
      ctx.fill();
    }

    // Learning rings are sparse (only annotated nodes), so a second pass is
    // cheaper than carrying the state into the batched fill above.
    if (z >= 0.3) {
      for (let pass = 0; pass < 2; pass++) {
        ctx.beginPath();
        let found = false;
        for (let i = 0; i < n; i++) {
          const code = learning[i];
          const status = code & 3;
          if (status === 0 || (pass === 0 ? status !== 1 : status !== 2)) continue;
          if (hiddenCommunities.has(community[i])) continue;
          const x = pos[i * 2], y = pos[i * 2 + 1];
          if (x < minWorldX || x > maxWorldX || y < minWorldY || y > maxWorldY) continue;
          const sx = screenX(x), sy = screenY(y);
          const r = nodeRadius(i) + 2;
          ctx.moveTo(sx + r, sy);
          ctx.arc(sx, sy, r, 0, TAU);
          found = true;
        }
        if (found) {
          ctx.strokeStyle = pass === 0 ? '#22c55e' : '#f59e0b';
          ctx.lineWidth = 1.5;
          ctx.stroke();
        }
      }
    }
  }

  function drawLabels(t) {
    // At the overview scale, cluster labels carry the structure.  Node labels
    // appear once the user zooms in, where they no longer overlap into noise.
    if (camera.scale < 0.55) return;
    const maxLabels = camera.scale < 1.2 ? 180 : 500;
    const w = canvas.clientWidth;
    const h = canvas.clientHeight;
    const minWorldX = worldX(0);
    const maxWorldX = worldX(w);
    const minWorldY = worldY(0);
    const maxWorldY = worldY(h);
    ctx.font = '11px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'bottom';
    ctx.fillStyle = t.label;
    let drawn = 0;
    for (const i of topNodes) {
      if (drawn >= maxLabels) break;
      if (hiddenCommunities.has(community[i])) continue;
      const x = pos[i * 2], y = pos[i * 2 + 1];
      if (x < minWorldX || x > maxWorldX || y < minWorldY || y > maxWorldY) continue;
      const sx = screenX(x), sy = screenY(y);
      ctx.fillText(labels[i], sx, sy - nodeRadius(i) - 2);
      drawn++;
    }
  }

  function drawCommunityLabels(t) {
    const maxLabels = camera.scale < 0.55 ? 10 : camera.scale < 1.2 ? 30 : 80;
    const w = canvas.clientWidth;
    const h = canvas.clientHeight;
    const minWorldX = worldX(0);
    const maxWorldX = worldX(w);
    const minWorldY = worldY(0);
    const maxWorldY = worldY(h);
    ctx.font = 'bold 11px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    let drawn = 0;
    const placed = [];
    for (const item of legend) {
      if (drawn >= maxLabels) break;
      if (hiddenCommunities.has(item.cid)) continue;
      const cx = centerX.get(item.cid);
      const cy = centerY.get(item.cid);
      if (cx === undefined || cy === undefined) continue;
      if (cx < minWorldX || cx > maxWorldX || cy < minWorldY || cy > maxWorldY) continue;
      const px = screenX(cx);
      const py = screenY(cy);
      const width = ctx.measureText(item.label).width + 8;
      const left = px - width / 2;
      const top = py - 8;
      const right = left + width;
      const bottom = top + 16;
      // Largest communities are first (legend is count-sorted); skip a label
      // that would overlap one already placed on screen instead of stacking a
      // row of unreadable pills.
      if (placed.some((r) => !(right < r.left || left > r.right || bottom < r.top || top > r.bottom))) continue;
      placed.push({ left, top, right, bottom });
      ctx.globalAlpha = 0.72;
      ctx.fillStyle = t.bg;
      ctx.fillRect(left, top, width, 16);
      ctx.globalAlpha = 0.9;
      ctx.fillStyle = item.color;
      ctx.fillText(item.label, px, py);
      drawn++;
    }
    ctx.globalAlpha = 1;
  }

  function convexHull(points) {
    if (points.length < 3) return points.slice();
    const p = points.slice().sort((a, b) => (a.x - b.x) || (a.y - b.y));
    const cross = (o, a, b) => (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    const build = (seq) => {
      const out = [];
      for (const q of seq) {
        while (out.length >= 2 && cross(out[out.length - 2], out[out.length - 1], q) <= 0) out.pop();
        out.push(q);
      }
      out.pop();
      return out;
    };
    const hull = build(p).concat(build(p.slice().reverse()));
    return hull.length >= 3 ? hull : p;
  }

  function drawHyperedges() {
    if (!meta.hyperedges || !meta.hyperedges.length || camera.scale < 0.4) return;
    // Every hyperedge the page carries is drawn: the export already caps
    // them (and says so in the stats line when it leaves them out).
    const limit = meta.hyperedges.length;
    for (let h = 0; h < limit; h++) {
      const he = meta.hyperedges[h];
      const points = [];
      for (const i of he.nodes) {
        if (hiddenCommunities.has(community[i])) continue;
        points.push({ x: pos[i * 2], y: pos[i * 2 + 1] });
      }
      if (points.length < 2) continue;
      // Two visible members are joined by a band; three or more get a hull.
      const hull = convexHull(points);
      const cx = points.reduce((s, p) => s + p.x, 0) / points.length;
      const cy = points.reduce((s, p) => s + p.y, 0) / points.length;
      ctx.beginPath();
      ctx.moveTo(screenX(hull[0].x), screenY(hull[0].y));
      for (let i = 1; i < hull.length; i++) ctx.lineTo(screenX(hull[i].x), screenY(hull[i].y));
      if (hull.length >= 3) {
        ctx.closePath();
        ctx.fillStyle = 'rgba(99, 102, 241, 0.10)';
        ctx.strokeStyle = 'rgba(99, 102, 241, 0.45)';
        ctx.lineWidth = 1.5;
        ctx.fill();
        ctx.stroke();
      } else {
        ctx.strokeStyle = 'rgba(99, 102, 241, 0.30)';
        ctx.lineWidth = 6;
        ctx.lineCap = 'round';
        ctx.stroke();
        ctx.lineCap = 'butt';
      }
      if (he.label) {
        ctx.fillStyle = '#6366f1';
        ctx.font = 'bold 11px sans-serif';
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        ctx.fillText(he.label, screenX(cx), screenY(cy));
      }
    }
  }

  function draw() {
    const t = theme();
    const w = canvas.clientWidth;
    const h = canvas.clientHeight;
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = t.bg;
    ctx.fillRect(0, 0, w, h);
    if (showEdges) drawEdges(t);
    drawNodes(t);
    drawHyperedges();
    if (showLabels) {
      drawLabels(t);
      drawCommunityLabels(t);
    }
    drawOverlay();
    if (loading) loading.classList.add('hidden');
    root.dataset.graphicleReady = '1';
    root.dataset.graphicleLoadMs = String(Math.round(performance.now() - startedAt));
  }

  function drawOverlay() {
    const t = theme();
    const w = overlay.clientWidth;
    const h = overlay.clientHeight;
    octx.clearRect(0, 0, w, h);
    const ids = new Set();
    if (hovered >= 0) ids.add(hovered);
    if (selected >= 0) ids.add(selected);
    if (!ids.size) return;
    for (const i of ids) {
      if (hiddenCommunities.has(community[i])) continue;
      const sx = screenX(pos[i * 2]);
      const sy = screenY(pos[i * 2 + 1]);
      const r = nodeRadius(i) + (i === selected ? 4 : 3);
      octx.beginPath();
      octx.arc(sx, sy, r, 0, TAU);
      octx.strokeStyle = i === selected ? t.ring : (colorByCid.get(community[i]) || '#888');
      octx.lineWidth = i === selected ? 2.5 : 2;
      octx.stroke();
      if (i === hovered) {
        octx.font = '12px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif';
        octx.textAlign = 'center';
        octx.textBaseline = 'bottom';
        octx.fillStyle = t.label;
        octx.fillText(labels[i], sx, sy - r - 4);
      }
    }
    // Mirror the vis-network edge tooltip: while a node is hovered or
    // selected, name the relationships of its edges on the map.
    const focus = selected >= 0 ? selected : hovered;
    if (focus >= 0 && !hiddenCommunities.has(community[focus])) {
      drawFocusedEdgeLabels(t, focus);
    }
  }

  function drawFocusedEdgeLabels(t, i) {
    // Only once the user has zoomed in enough for the text to be readable
    // without covering the whole cluster.
    if (camera.scale < 0.9) return;
    const incident = adj[i] || [];
    if (!incident.length) return;
    octx.font = '10px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif';
    octx.textAlign = 'center';
    octx.textBaseline = 'middle';
    const placed = [];
    let drawn = 0;
    const ax = screenX(pos[i * 2]);
    const ay = screenY(pos[i * 2 + 1]);
    for (const e of incident) {
      if (drawn >= 40) break;
      const rel = relations[edgeRelation[e]] || '';
      if (!rel) continue;
      const nb = edgeSrc[e] === i ? edgeTgt[e] : edgeSrc[e];
      if (hiddenCommunities.has(community[nb])) continue;
      const bx = screenX(pos[nb * 2]);
      const by = screenY(pos[nb * 2 + 1]);
      if (Math.hypot(bx - ax, by - ay) < 34) continue;
      const mx = (ax + bx) / 2;
      const my = (ay + by) / 2;
      if (mx < 0 || mx > overlay.clientWidth || my < 0 || my > overlay.clientHeight) continue;
      const width = octx.measureText(rel).width + 6;
      const rect = { left: mx - width / 2, top: my - 7, right: mx + width / 2, bottom: my + 7 };
      if (placed.some((r) => !(rect.right < r.left || rect.left > r.right || rect.bottom < r.top || rect.top > r.bottom))) continue;
      placed.push(rect);
      octx.globalAlpha = 0.78;
      octx.fillStyle = t.bg;
      octx.fillRect(rect.left, rect.top, width, 14);
      octx.globalAlpha = 0.95;
      octx.fillStyle = t.label;
      octx.fillText(rel, mx, my);
      drawn++;
    }
    octx.globalAlpha = 1;
  }

  function pick(mx, my) {
    const wx = worldX(mx), wy = worldY(my);
    const gx = Math.floor(wx / GRID), gy = Math.floor(wy / GRID);
    const reach = Math.min(8, Math.ceil(Math.max(10 / camera.scale, 8) / GRID));
    let best = -1;
    let bestD = Infinity;
    for (let dx = -reach; dx <= reach; dx++) {
      for (let dy = -reach; dy <= reach; dy++) {
        const bucket = grid.get(cellKey(gx + dx, gy + dy));
        if (!bucket) continue;
        for (const i of bucket) {
          if (hiddenCommunities.has(community[i])) continue;
          const ddx = pos[i * 2] - wx;
          const ddy = pos[i * 2 + 1] - wy;
          const d2 = ddx * ddx + ddy * ddy;
          if (d2 < bestD) { bestD = d2; best = i; }
        }
      }
    }
    if (best < 0) return -1;
    const hitWorld = Math.max(8, nodeRadius(best) + 4) / camera.scale;
    return bestD <= hitWorld * hitWorld ? best : -1;
  }

  function showInfo(i) {
    const box = $('info-content');
    if (!box) return;
    box.replaceChildren();
    const add = (name, value) => {
      const row = document.createElement('div');
      row.className = 'field';
      const b = document.createElement('b');
      b.textContent = name;
      row.append(b, document.createTextNode(' ' + String(value)));
      box.append(row);
    };
    add('Node:', labels[i]);
    add('Type:', fileTypes[fileTypeIds[i]] || 'unknown');
    add('Community:', nameByCid.get(community[i]) || 'Community ' + community[i]);
    const source = sources[sourceIds[i]] || '-';
    add('Source:', source);
    add('Degree:', degree[i]);
    const learn = learning[i] & 3;
    if (learn) {
      const status = learn === 1 ? 'preferred' : learn === 2 ? 'contested' : 'annotated';
      add('Learning:', status + ((learning[i] & 4) ? ' (stale)' : ''));
    }
    const incident = adj[i] || [];
    if (incident.length) {
      const heading = document.createElement('div');
      heading.className = 'field';
      heading.style.cssText = 'margin-top:8px;color:var(--text-2);font-size:11px';
      heading.textContent = 'Neighbors (' + incident.length + ')';
      box.append(heading);
      const list = document.createElement('div');
      list.id = 'neighbors-list';
      const seen = new Set();
      for (const e of incident) {
        const nb = edgeSrc[e] === i ? edgeTgt[e] : edgeSrc[e];
        const relation = relations[edgeRelation[e]] || '';
        // Keep parallel edges that carry different relations: dedupe per
        // neighbor+relation pair, not per neighbor.
        const key = nb + '\u0000' + relation;
        if (seen.has(key)) continue;
        seen.add(key);
        if (seen.size > 80) break;
        const link = document.createElement('span');
        link.className = 'neighbor-link';
        link.style.borderLeftColor = colorByCid.get(community[nb]) || '#555';
        link.dataset.idx = String(nb);
        const arrow = relation ? (edgeSrc[e] === i ? '\u2192 ' : '\u2190 ') : '';
        link.textContent = relation
          ? labels[nb] + '  ' + arrow + relation
          : labels[nb];
        link.title = relation ? labels[nb] + ' \u2014 ' + relation : labels[nb];
        list.append(link);
      }
      box.append(list);
    }
  }

  function focusIndex(i) {
    if (i < 0 || i >= n) return;
    const x = pos[i * 2], y = pos[i * 2 + 1];
    camera.x = x;
    camera.y = y;
    camera.scale = Math.max(camera.scale, 1.2);
    selected = i;
    showInfo(i);
    requestDraw();
  }

  // Pointer / wheel interaction.
  let dragging = false;
  let dragMoved = false;
  let lastX = 0;
  let lastY = 0;
  canvas.addEventListener('pointerdown', (e) => {
    canvas.setPointerCapture(e.pointerId);
    dragging = true;
    dragMoved = false;
    lastX = e.clientX;
    lastY = e.clientY;
  });
  canvas.addEventListener('pointermove', (e) => {
    const rect = canvas.getBoundingClientRect();
    const mx = e.clientX - rect.left;
    const my = e.clientY - rect.top;
    if (dragging) {
      const dx = e.clientX - lastX;
      const dy = e.clientY - lastY;
      if (Math.abs(dx) + Math.abs(dy) > 2) dragMoved = true;
      camera.x -= dx / camera.scale;
      camera.y -= dy / camera.scale;
      lastX = e.clientX;
      lastY = e.clientY;
      requestDraw();
      return;
    }
    const next = pick(mx, my);
    if (next !== hovered) {
      hovered = next;
      canvas.style.cursor = hovered >= 0 ? 'pointer' : 'grab';
      drawOverlay();
    }
  });
  canvas.addEventListener('pointerup', (e) => {
    dragging = false;
    if (dragMoved) return;
    const rect = canvas.getBoundingClientRect();
    const i = pick(e.clientX - rect.left, e.clientY - rect.top);
    if (i >= 0) {
      selected = i;
      showInfo(i);
      drawOverlay();
    }
  });
  canvas.addEventListener('pointerleave', () => {
    if (dragging) return;
    if (hovered !== -1) { hovered = -1; drawOverlay(); }
  });
  canvas.addEventListener('wheel', (e) => {
    e.preventDefault();
    const rect = canvas.getBoundingClientRect();
    const mx = e.clientX - rect.left;
    const my = e.clientY - rect.top;
    const beforeX = worldX(mx), beforeY = worldY(my);
    const factor = Math.exp(-e.deltaY * 0.0015);
    camera.scale = clamp(camera.scale * factor, 0.002, 24);
    const afterX = worldX(mx), afterY = worldY(my);
    camera.x += beforeX - afterX;
    camera.y += beforeY - afterY;
    requestDraw();
  }, { passive: false });
  canvas.addEventListener('dblclick', () => fit());
  window.addEventListener('resize', resize);

  // Search.
  const searchInput = $('search');
  const searchResults = $('search-results');
  let searchTimer = null;
  if (searchInput && searchResults) {
    searchInput.addEventListener('input', () => {
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => {
        const q = searchInput.value.toLowerCase().trim();
        searchResults.replaceChildren();
        if (!q) { searchResults.style.display = 'none'; return; }
        const matches = [];
        for (let i = 0; i < n && matches.length < 20; i++) {
          if (lowerLabels[i].includes(q)) matches.push(i);
        }
        if (!matches.length) { searchResults.style.display = 'none'; return; }
        searchResults.style.display = 'block';
        for (const i of matches) {
          const el = document.createElement('div');
          el.className = 'search-item';
          el.textContent = labels[i];
          el.style.borderLeft = '3px solid ' + (colorByCid.get(community[i]) || '#555');
          el.style.paddingLeft = '8px';
          el.addEventListener('click', () => {
            focusIndex(i);
            searchResults.style.display = 'none';
            searchInput.value = '';
          });
          searchResults.append(el);
        }
      }, 80);
    });
    document.addEventListener('click', (e) => {
      if (!searchResults.contains(e.target) && e.target !== searchInput) {
        searchResults.style.display = 'none';
      }
    });
  }

  // Neighbor links.
  document.addEventListener('click', (e) => {
    const el = e.target.closest && e.target.closest('.neighbor-link');
    if (el && el.dataset.idx !== undefined) focusIndex(Number(el.dataset.idx));
  });

  // Legend.
  const legendEl = $('legend');
  const selectAllCb = $('select-all-cb');
  function updateSelectAllState() {
    syncLegendGroups();
    if (!selectAllCb) return;
    const total = legend.length;
    const hidden = hiddenCommunities.size;
    selectAllCb.checked = hidden === 0;
    selectAllCb.indeterminate = hidden > 0 && hidden < total;
  }
  function toggleAllCommunities(hide, scope = document) {
    const selected = new Set();
    scope.querySelectorAll('.legend-item').forEach((item) => {
      selected.add(item.dataset.community);
      hide ? item.classList.add('dimmed') : item.classList.remove('dimmed');
    });
    scope.querySelectorAll('.legend-cb').forEach((cb) => { cb.checked = !hide; });
    for (const item of legend) {
      if (!selected.has(item.communityId)) continue;
      if (hide) hiddenCommunities.add(item.cid); else hiddenCommunities.delete(item.cid);
    }
    updateSelectAllState();
    requestDraw();
  }
  if (selectAllCb) {
    selectAllCb.addEventListener('change', () => toggleAllCommunities(!selectAllCb.checked));
  }
  if (legendEl) {
    for (const item of legend) {
      const row = document.createElement('div');
      row.className = 'legend-item';
      row.dataset.community = item.communityId;
      const cb = document.createElement('input');
      cb.type = 'checkbox';
      cb.className = 'legend-cb';
      cb.checked = true;
      cb.addEventListener('change', (e) => {
        e.stopPropagation();
        if (cb.checked) {
          hiddenCommunities.delete(item.cid);
          row.classList.remove('dimmed');
        } else {
          hiddenCommunities.add(item.cid);
          row.classList.add('dimmed');
        }
        updateSelectAllState();
        requestDraw();
      });
      const dot = document.createElement('div');
      dot.className = 'legend-dot';
      dot.style.background = item.color;
      const label = document.createElement('span');
      label.className = 'legend-label';
      label.textContent = item.label;
      const count = document.createElement('span');
      count.className = 'legend-count';
      count.textContent = String(item.count);
      row.append(cb, dot, label, count);
      row.addEventListener('click', (e) => {
        if (e.target === cb) return;
        cb.checked = !cb.checked;
        cb.dispatchEvent(new Event('change'));
      });
      legendEl.append(row);
    }
    enableLegendReordering(legendEl);
    enableLegendGrouping(legendEl, toggleAllCommunities);
  }
  updateSelectAllState();

  // Theme toggle, same storage key as the vis-network renderer.
  const THEME_KEY = 'graphicle-theme';
  const themeMQ = window.matchMedia ? window.matchMedia('(prefers-color-scheme: light)') : null;
  function themePref() {
    let p = null;
    try { p = localStorage.getItem(THEME_KEY); } catch (e) {}
    return (p === 'light' || p === 'dark' || p === 'system') ? p : null;
  }
  function applyTheme(pref) {
    const t = pref === 'light' ? 'light' : (pref === 'system' && themeMQ && themeMQ.matches) ? 'light' : 'dark';
    root.setAttribute('data-theme', t);
    document.querySelectorAll('[data-theme-choice]').forEach((b) => {
      b.setAttribute('aria-pressed', String(b.dataset.themeChoice === (pref || 'dark')));
    });
    requestDraw();
  }
  document.querySelectorAll('[data-theme-choice]').forEach((b) => {
    b.addEventListener('click', () => {
      const pref = b.dataset.themeChoice;
      try { localStorage.setItem(THEME_KEY, pref); } catch (e) {}
      applyTheme(pref);
    });
  });
  if (themeMQ) {
    const onChange = () => { if (themePref() === 'system') applyTheme('system'); };
    if (themeMQ.addEventListener) themeMQ.addEventListener('change', onChange);
    else if (themeMQ.addListener) themeMQ.addListener(onChange);
  }
  applyTheme(themePref());

  // Toolbar.
  $('fit-btn').addEventListener('click', () => fit());
  const edgesBtn = $('edges-btn');
  edgesBtn.addEventListener('click', () => {
    showEdges = !showEdges;
    edgesBtn.setAttribute('aria-pressed', String(showEdges));
    requestDraw();
  });
  const labelsBtn = $('labels-btn');
  labelsBtn.addEventListener('click', () => {
    showLabels = !showLabels;
    labelsBtn.setAttribute('aria-pressed', String(showLabels));
    requestDraw();
  });

  // Initial paint.  resize() calls fit() on the first successful layout.
  resize();
})().catch((err) => {
  console.error(err);
  const loading = document.getElementById('loading');
  if (loading) {
    loading.classList.remove('hidden');
    loading.textContent = 'Could not load the graph: ' + (err && err.message ? err.message : err);
  }
});
