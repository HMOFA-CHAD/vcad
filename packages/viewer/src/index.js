// @vcad/viewer: vcad's WebGPU path tracer in a canvas.
//
// A baked scene (scene.json + two gzip'd slabs, see ../README.md) is traced
// by kosm-render's GPU tier compiled to wasm. There is no CAD kernel here:
// posing a joint, swapping a tool and changing a colourway are each a
// partial write of a few hundred bytes into buffers already on the GPU.
//
// `glue` is the wasm-bindgen module, inlined above this file by
// scripts/build.mjs so the whole viewer ships as viewer.js + viewer_bg.wasm.

/* global glue */

const DEG = Math.PI / 180;

// Samples per pixel a still picture is accumulated to.
const SETTLE_SAMPLES = 64;
// How long after the last change (and with the pointer up) settling starts.
const SETTLE_DELAY_MS = 140;
// Full-resolution passes traced before the first one is shown: the draft
// stays on screen rather than flashing to a 1-sample image.
const SETTLE_HIDDEN_PASSES = 12;
// While the pointer is held still, the draft keeps accumulating up to this.
const DRAFT_SAMPLES = 12;
const DRAFT_BURST = 4; // samples in a draft frame when no pointer is down
// What a draft pass should cost, and what settling should cost in all.
const DRAFT_BUDGET_MS = 26;
const SETTLE_BUDGET_MS = 3000;
const SETTLE_TICK_MS = 48; // how long a batch of settle passes may hold the queue
const MIN_DRAFT_PIXELS = 30_000;
const MIN_SETTLE_PIXELS = 110_000;
const MAX_SETTLE_PIXELS = 700_000;
// Later passes trace deeper paths than the first; measured, not derived.
const SETTLE_COST_OVER_DRAFT = 1.7;
const ORBIT_DEG_PER_PX = 0.35;

// ---------------------------------------------------------------- boot

let boot = null;
let lost = null;
const live = new Set();

function ensure() {
  if (lost) return Promise.reject(new Error(lost));
  if (!boot) {
    boot = (async () => {
      if (typeof navigator === 'undefined' || !navigator.gpu) {
        throw new Error('WebGPU is not available in this browser');
      }
      await glue.default({ module_or_path: new URL('viewer_bg.wasm', import.meta.url) });
      glue.setErrorHandler((kind, message) => {
        if (kind === 'lost') lost = `the GPU device was lost (${message})`;
        for (const v of [...live]) v._fail(new Error(kind === 'lost' ? lost : `GPU error: ${message}`));
      });
      await glue.init();
    })();
    // A failed boot is not cached: the page may retry (e.g. after the user
    // enables hardware acceleration), and init() is safe to call again.
    boot.catch(() => {
      boot = null;
    });
  }
  return boot;
}

/** True only if WebGPU is there and an adapter and a device come up. */
export async function supported() {
  try {
    await ensure();
    return !lost;
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------- loading

async function fetchBytes(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  let bytes = new Uint8Array(await res.arrayBuffer());
  // The slabs are stored gzip'd and decoded here, because a static host
  // does not compress application/octet-stream. If a server already decoded
  // them (Content-Encoding), the magic is gone and this is skipped.
  if (bytes.length > 2 && bytes[0] === 0x1f && bytes[1] === 0x8b) {
    const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream('gzip'));
    bytes = new Uint8Array(await new Response(stream).arrayBuffer());
  }
  return bytes;
}

// Undo the bake's byte shuffle: byte plane b of every `stride`-byte record
// was stored together, which is what makes float records compress.
function unshuffle(bytes, stride) {
  const n = bytes.length / stride;
  const out = new Uint8Array(bytes.length);
  for (let b = 0; b < stride; b++) {
    const plane = b * n;
    for (let i = 0, o = b; i < n; i++, o += stride) out[o] = bytes[plane + i];
  }
  return out;
}

async function fetchChunk(base, part) {
  let bytes = await fetchBytes(new URL(part.url, base));
  if (part.filter === 'shuffle') bytes = unshuffle(bytes, part.stride);
  if (bytes.length !== part.bytes) {
    throw new Error(`${part.url}: ${bytes.length} bytes, expected ${part.bytes}`);
  }
  return bytes;
}

async function fetchScene(url) {
  const base = new URL(url, document.baseURI);
  const res = await fetch(base);
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  const manifest = await res.json();
  if (manifest.format !== 'vcad-viewer-scene' || manifest.version !== 1) {
    throw new Error(`${url}: not a vcad-viewer-scene v1 manifest`);
  }
  return { base, manifest };
}

// ---------------------------------------------------------------- viewer

class Viewer {
  constructor(canvas, opts) {
    this.canvas = canvas;
    this.orbit = opts.orbit !== false;
    this.listeners = { ready: new Set(), settled: new Set(), error: new Set() };
    this.isReady = false; // a frame of the current scene is on the canvas
    this.dead = false;
    this.renderer = null;
    this.scene = null; // { base, manifest, tools: Map(id -> 'loading' | 'ready') }
    this.colorway = opts.colorway ?? null;
    this.tool = opts.tool ?? null;
    this.wanted = this.tool; // the last tool asked for, shown or still loading
    this.view = null; // { azimuth, elevation } in degrees
    this.loadToken = 0;
    this.toolToken = 0;

    // The render loop's state.
    this.phase = 'idle'; // 'draft' | 'settle' | 'idle'
    this.frame = 0;
    this.changed = false;
    this.lastChange = 0;
    this.running = false;
    this.pointer = null;
    this.timer = 0;
    this.msPerPixel = 0; // smoothed cost of one draft pass, per pixel
    this.passes = 0;
    this.batch = 1; // settle passes per tick
    this.renderSize = [0, 0];
    this.settleStart = 0;
    this.stats = { draftMs: 0, draftSize: [0, 0], settleMs: 0, settleSize: [0, 0], samples: 0 };

    this._saved = { touchAction: canvas.style.touchAction, cursor: canvas.style.cursor };
    this._onDown = (e) => this._pointerDown(e);
    this._onMove = (e) => this._pointerMove(e);
    this._onUp = (e) => this._pointerUp(e);
    if (this.orbit) {
      // Horizontal drags orbit; vertical touch drags still scroll the page.
      canvas.style.touchAction = 'pan-y';
      canvas.style.cursor = 'grab';
      canvas.addEventListener('pointerdown', this._onDown);
      canvas.addEventListener('pointermove', this._onMove);
      canvas.addEventListener('pointerup', this._onUp);
      canvas.addEventListener('pointercancel', this._onUp);
    }
    this._observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => this.resize());
    this._observer?.observe(canvas);
  }

  // ---- events

  emit(type, payload) {
    for (const fn of [...this.listeners[type]]) {
      try {
        fn(payload);
      } catch (e) {
        console.error(e);
      }
    }
  }

  // A problem the viewer survives (a tool that would not load): say so and carry on.
  _warn(error) {
    error.fatal = false;
    this.emit('error', error);
  }

  // The end of this viewer: stop, blank the canvas, say why. Never throws.
  _fail(error) {
    if (this.dead) return;
    error.fatal = true;
    this._teardown();
    this.emit('error', error);
  }

  _teardown() {
    this.dead = true;
    live.delete(this);
    clearTimeout(this.timer);
    const c = this.canvas;
    c.removeEventListener('pointerdown', this._onDown);
    c.removeEventListener('pointermove', this._onMove);
    c.removeEventListener('pointerup', this._onUp);
    c.removeEventListener('pointercancel', this._onUp);
    c.style.touchAction = this._saved.touchAction;
    c.style.cursor = this._saved.cursor;
    this._observer?.disconnect();
    try {
      this.renderer?.free();
    } catch {
      /* the device may already be gone */
    }
    this.renderer = null;
    // Resizing a canvas drops its drawing buffer: this is what blanks it.
    try {
      c.width = c.width; // eslint-disable-line no-self-assign
    } catch {
      /* nothing to blank */
    }
  }

  // ---- scenes

  async load(url) {
    const token = ++this.loadToken;
    const { base, manifest } = await fetchScene(url);
    const tool = this._toolFor(manifest, this.wanted);
    const [nodes, triangles, chunk] = await Promise.all([
      fetchChunk(base, manifest.slabs.nodes),
      fetchChunk(base, manifest.slabs.triangles),
      tool ? this._fetchTool(base, manifest.tools[tool]) : null,
    ]);
    if (this.dead || token !== this.loadToken) return false;

    if (!this.renderer) {
      this.renderer = new glue.Renderer(this.canvas, navigator.gpu.getPreferredCanvasFormat());
      this._sizeCanvas();
    }
    // The slabs at their allocated size: what was baked, then room for tools.
    const full = (bytes, capacity) => {
      const out = new Uint8Array(capacity);
      out.set(bytes);
      return out;
    };
    const links = new Float32Array(manifest.links.length * 9);
    manifest.links.forEach((l, i) => {
      const [lo, hi] = l.range ?? [0, 0];
      links.set([l.parent ?? -1, ...(l.axis ?? [0, 0, 0]), ...l.origin, lo * DEG, hi * DEG], i * 9);
    });
    const instances = new Float32Array(manifest.instances.length * 9);
    manifest.instances.forEach((n, i) => {
      instances.set([n.link ?? -1, n.root, ...n.bounds[0], ...n.bounds[1], 0], i * 9);
    });
    const ways = Object.keys(manifest.colorways);
    const perWay = manifest.materials.length;
    const materials = new Float32Array(ways.length * perWay * 8);
    ways.forEach((id, w) => {
      manifest.colorways[id].forEach((m, k) => materials.set(m, (w * perWay + k) * 8));
    });
    const look = manifest.look ?? {};
    const lights = new Float32Array((look.lights ?? []).flatMap((l) => [...l.center, ...l.u, ...l.v, ...l.emission]));
    const [w, h] = this._draftSize();
    this.renderer.loadScene(
      full(nodes, manifest.slabs.nodes.capacity),
      full(triangles, manifest.slabs.triangles.capacity),
      links,
      instances,
      materials,
      lights,
      w,
      h,
    );
    this.renderSize = [w, h];
    this.renderer.setLook(look.theme ?? 1, look.background ?? 0, !!look.ground, look.maxDepth ?? 6, look.fireflyClamp ?? 12);
    const env = look.environment;
    if (env) this.renderer.setEnvironment(new Float32Array([...env.zenith, ...env.horizon, ...env.ground]), env.intensity);

    this.scene = { base, manifest, tools: new Map() };
    this.isReady = false;
    if (tool) {
      this._writeTool(manifest.tools[tool], chunk);
      this.scene.tools.set(tool, 'ready');
    }
    this.tool = tool;
    this._showTool();
    if (!(this.colorway in manifest.colorways)) this.colorway = manifest.defaultColorway ?? ways[0];
    this.renderer.setMaterialBase(ways.indexOf(this.colorway) * perWay);
    for (const j of manifest.joints) this.renderer.setAngle(j.link, (j.value ?? 0) * DEG);
    // The camera's direction is the viewer's, kept across scenes; where it
    // looks and from how far is the scene's.
    const cam = manifest.camera;
    this.view ??= { azimuth: cam.azimuth, elevation: cam.elevation };
    this._clampView();
    this._invalidate();
    return true;
  }

  // The tool to show in `manifest` when `wanted` was asked for.
  _toolFor(manifest, wanted) {
    return wanted != null && manifest.tools && wanted in manifest.tools ? wanted : null;
  }

  async _fetchTool(base, tool) {
    const [nodes, triangles] = await Promise.all([fetchChunk(base, tool.nodes), fetchChunk(base, tool.triangles)]);
    return { nodes, triangles };
  }

  _writeTool(tool, chunk) {
    this.renderer.writeChunk(false, tool.nodes.offset, chunk.nodes);
    this.renderer.writeChunk(true, tool.triangles.offset, chunk.triangles);
  }

  // Exactly one end-of-arm instance is visible: the active tool's, or the
  // bare flange when there is none.
  _showTool() {
    this.scene.manifest.instances.forEach((n, i) => {
      const on = n.tool === undefined ? true : n.tool === (this.tool ?? null);
      this.renderer.setVisible(i, on);
    });
  }

  // ---- the contract

  setColorway(id) {
    if (this.dead || !this.scene) return;
    const ways = Object.keys(this.scene.manifest.colorways);
    const i = ways.indexOf(id);
    if (i < 0) return console.warn(`[vcad-viewer] this scene has no colourway "${id}"`);
    this.colorway = id;
    this.renderer.setMaterialBase(i * this.scene.manifest.materials.length);
    this._invalidate();
  }

  async setTool(id) {
    if (this.dead || !this.scene) return;
    const scene = this.scene;
    id = id ?? null;
    if (id !== null && !(scene.manifest.tools && id in scene.manifest.tools)) {
      return console.warn(`[vcad-viewer] this scene has no tool "${id}"`);
    }
    const token = ++this.toolToken;
    this.wanted = id;
    if (id !== null && scene.tools.get(id) !== 'ready') {
      try {
        const chunk = await this._fetchTool(scene.base, scene.manifest.tools[id]);
        if (this.dead || this.scene !== scene) return;
        this._writeTool(scene.manifest.tools[id], chunk);
        scene.tools.set(id, 'ready');
      } catch (e) {
        if (!this.dead) this._warn(e instanceof Error ? e : new Error(String(e)));
        return;
      }
      if (token !== this.toolToken) return; // a later setTool won
    }
    this.tool = id;
    this._showTool();
    this._invalidate();
  }

  async loadScene(url) {
    if (this.dead) return false;
    try {
      return await this.load(url);
    } catch (e) {
      if (!this.dead) this._warn(e instanceof Error ? e : new Error(String(e)));
      return false;
    }
  }

  setView(azimuthDeg, elevationDeg) {
    if (this.dead || !this.view) return;
    if (Number.isFinite(azimuthDeg)) this.view.azimuth = azimuthDeg;
    if (Number.isFinite(elevationDeg)) this.view.elevation = elevationDeg;
    this._clampView();
    this._invalidate();
  }

  setJoint(name, degrees) {
    if (this.dead || !this.scene || !Number.isFinite(degrees)) return undefined;
    const joint = this.scene.manifest.joints.find((j) => j.name === name || j.name.split('_')[0] === name);
    if (!joint) {
      console.warn(`[vcad-viewer] this scene has no joint "${name}"`);
      return undefined;
    }
    const set = this.renderer.setAngle(joint.link, degrees * DEG) / DEG;
    this._invalidate();
    return set;
  }

  resize() {
    if (this.dead || !this.renderer) return;
    if (this._sizeCanvas()) this._invalidate();
  }

  destroy() {
    if (this.dead) return;
    this._teardown();
  }

  on(type, fn) {
    this.listeners[type]?.add(fn);
    // `ready` is a state as much as an event: a listener added after the first frame still hears it.
    if (type === 'ready' && this.isReady) queueMicrotask(() => this.listeners.ready.has(fn) && !this.dead && fn({ ...this.stats }));
    return () => this.listeners[type]?.delete(fn);
  }

  // ---- sizes

  // Match the canvas's backing store to its box, in device pixels (a phone's
  // 3x is capped at 2x: the tracer cannot fill it and the blit only costs).
  _sizeCanvas() {
    const c = this.canvas;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(1, Math.round(c.clientWidth * dpr));
    const h = Math.max(1, Math.round(c.clientHeight * dpr));
    if (c.width === w && c.height === h && this._sized) return false;
    c.width = w;
    c.height = h;
    this.renderer.setCanvasSize(w, h);
    this._sized = true;
    return true;
  }

  // The canvas's shape at about `pixels` pixels, never more than the canvas has.
  _fit(pixels) {
    const { width, height } = this.canvas;
    const k = Math.min(1, Math.sqrt(pixels / (width * height)));
    // Even sizes, and coarse steps so a small change in the budget does not reallocate.
    const snap = (v) => Math.max(16, Math.round((v * k) / 16) * 16);
    return k === 1 ? [width, height] : [snap(width), snap(height)];
  }

  _draftSize() {
    const guess = this.msPerPixel ? DRAFT_BUDGET_MS / this.msPerPixel : 110_000;
    return this._fit(Math.max(MIN_DRAFT_PIXELS, Math.min(guess, this._settlePixels())));
  }

  _settlePixels() {
    if (!this.msPerPixel) return MIN_SETTLE_PIXELS * 2;
    const affordable = SETTLE_BUDGET_MS / (SETTLE_SAMPLES * this.msPerPixel * SETTLE_COST_OVER_DRAFT);
    return Math.max(MIN_SETTLE_PIXELS, Math.min(affordable, MAX_SETTLE_PIXELS));
  }

  _setRenderSize([w, h]) {
    if (this.renderSize[0] === w && this.renderSize[1] === h) return;
    this.renderer.setRenderSize(w, h);
    this.renderSize = [w, h];
  }

  // ---- camera

  _clampView() {
    const [lo, hi] = this.scene?.manifest.camera.elevationRange ?? [0, 80];
    this.view.elevation = Math.min(hi, Math.max(lo, this.view.elevation));
    this.view.azimuth = ((((this.view.azimuth + 180) % 360) + 360) % 360) - 180;
  }

  _applyCamera() {
    const cam = this.scene.manifest.camera;
    const az = this.view.azimuth * DEG;
    const el = this.view.elevation * DEG;
    // The scene's distance frames it at the scene's own aspect; a narrower
    // canvas backs off so the same width still fits.
    const aspect = this.canvas.width / this.canvas.height;
    const d = cam.distance * Math.max(1, (cam.aspect ?? aspect) / aspect);
    const [tx, ty, tz] = cam.target;
    this.renderer.setCamera(
      tx + d * Math.cos(el) * Math.cos(az),
      ty + d * Math.cos(el) * Math.sin(az),
      tz + d * Math.sin(el),
      tx,
      ty,
      tz,
      cam.fov * DEG,
    );
  }

  // ---- pointer

  _pointerDown(e) {
    if (this.dead || !this.view || (e.pointerType === 'mouse' && e.button !== 0)) return;
    this.pointer = { id: e.pointerId, x: e.clientX, y: e.clientY };
    this.canvas.setPointerCapture?.(e.pointerId);
    this.canvas.style.cursor = 'grabbing';
  }

  _pointerMove(e) {
    const p = this.pointer;
    if (!p || p.id !== e.pointerId || this.dead) return;
    const dx = e.clientX - p.x;
    const dy = e.clientY - p.y;
    if (!dx && !dy) return;
    p.x = e.clientX;
    p.y = e.clientY;
    this.view.azimuth -= dx * ORBIT_DEG_PER_PX;
    this.view.elevation += dy * ORBIT_DEG_PER_PX;
    this._clampView();
    this._invalidate();
  }

  _pointerUp(e) {
    if (!this.pointer || this.pointer.id !== e.pointerId) return;
    this.pointer = null;
    if (this.dead) return;
    this.canvas.style.cursor = 'grab';
    this.lastChange = performance.now();
    this._kick();
  }

  // ---- the loop
  //
  // draft:  1 sample per pass at a size that keeps a pass near
  //         DRAFT_BUDGET_MS, restarted by every change.
  // settle: once nothing has changed for SETTLE_DELAY_MS and the pointer is
  //         up, accumulate SETTLE_SAMPLES at the settle size.
  // idle:   nothing is scheduled at all until the next change.

  _invalidate() {
    this.changed = true;
    // Changes arriving in a stream (a joint on a slider) are treated like a drag.
    this.stream = performance.now() - this.lastChange < 300;
    this.lastChange = performance.now();
    this._kick();
  }

  _kick() {
    if (this.running || this.dead || !this.scene) return;
    clearTimeout(this.timer);
    this.running = true;
    requestAnimationFrame(() => this._tick());
  }

  async _tick() {
    try {
      const again = await this._step();
      this.running = false;
      // `changed`: something was set while this pass was finishing (from a `settled` handler, say).
      if (again === true || this.changed) this._kick();
      else if (typeof again === 'number' && !this.dead) {
        this.timer = setTimeout(() => this._kick(), again);
      }
    } catch (e) {
      this.running = false;
      this._fail(e instanceof Error ? e : new Error(String(e)));
    }
  }

  // One pass. Returns true to run again next frame, a delay in ms to look
  // again later, or false when there is nothing left to do.
  async _step() {
    if (this.dead || !this.scene) return false;
    if (this.canvas.clientWidth === 0 || this.canvas.clientHeight === 0) return false;
    if (this.changed) {
      this.changed = false;
      this.phase = 'draft';
      this.frame = 0;
    }
    const still = !this.pointer && performance.now() - this.lastChange >= SETTLE_DELAY_MS;
    // (A settle needs a measured draft pass to size itself: the first few after start-up are waited for.)
    if (this.phase === 'draft' && still && this.frame > 0 && (this.msPerPixel || this.frame >= 3)) {
      this.phase = 'settle';
      this.frame = 0;
      this.settleStart = performance.now();
    }

    if (this.phase === 'draft') {
      if (this.frame >= DRAFT_SAMPLES) {
        // Held still with the pointer down: wait for it, burning nothing.
        return this.pointer ? false : SETTLE_DELAY_MS;
      }
      if (this.frame === 0) this._setRenderSize(this._draftSize());
      this._applyCamera();
      const t0 = performance.now();
      // Under the pointer one sample a frame keeps the picture moving. A change
      // made from outside (a tool, a colour, a joint) has no such hurry: a few
      // samples go into the first frame it shows, so it is not a burst of noise.
      const n = this.pointer || this.stream ? 1 : Math.min(DRAFT_BURST, DRAFT_SAMPLES - this.frame);
      let last;
      for (let i = 0; i < n; i++) last = this.renderer.render(++this.frame, i === n - 1);
      await last;
      if (this.dead) return false;
      const ms = (performance.now() - t0) / n;
      // The first pass a device ever runs pays for pipeline warm-up: it says
      // nothing about the steady cost, so it is not measured.
      if (this.passes++ > 0) {
        const per = ms / (this.renderSize[0] * this.renderSize[1]);
        // A hitch (a busy main thread, a throttled tab) must not shrink the picture for good.
        const seen = this.msPerPixel ? Math.min(per, this.msPerPixel * 2) : per;
        this.msPerPixel = this.msPerPixel ? this.msPerPixel * 0.7 + seen * 0.3 : seen;
      }
      this.stats.draftMs = ms;
      this.stats.draftSize = [...this.renderSize];
      if (!this.isReady) {
        this.isReady = true;
        this.emit('ready', { ...this.stats });
      }
      return true;
    }

    if (this.phase === 'settle') {
      if (this.frame === 0) {
        this._setRenderSize(this._fit(this._settlePixels()));
        this.batch = 1;
      }
      this._applyCamera();
      // Several passes a tick, shown once: the queue takes them back to
      // back, where one pass per animation frame would leave the GPU idle
      // most of the time.
      const n = Math.min(this.batch, SETTLE_SAMPLES - this.frame);
      const t0 = performance.now();
      let last;
      for (let i = 0; i < n; i++) {
        ++this.frame;
        last = this.renderer.render(this.frame, i === n - 1 && this.frame > SETTLE_HIDDEN_PASSES);
      }
      await last;
      const ms = performance.now() - t0;
      if (ms < SETTLE_TICK_MS * 0.6) this.batch = Math.min(this.batch + 1, 16);
      else if (ms > SETTLE_TICK_MS * 1.5) this.batch = Math.max(1, this.batch >> 1);
      if (this.dead || this.changed) return !this.dead;
      if (this.frame < SETTLE_SAMPLES) return true;
      this.phase = 'idle';
      this.stats.settleMs = performance.now() - this.settleStart;
      this.stats.settleSize = [...this.renderSize];
      this.stats.samples = this.frame;
      this.emit('settled', { ...this.stats });
      return false;
    }
    return false;
  }
}

/**
 * Trace `opts.scene` (the URL of a scene.json) into `canvas`.
 *
 * Rejects if WebGPU is missing, no device comes up, or the scene cannot be
 * loaded. After it resolves nothing throws: problems arrive as `error` events.
 */
export async function createViewer(canvas, opts = {}) {
  if (!canvas || !opts.scene) throw new Error('createViewer(canvas, { scene }) needs a canvas and a scene URL');
  await ensure();
  // One viewer per canvas: a second takes it over from the first.
  for (const old of [...live]) if (old.canvas === canvas) old._teardown();
  const v = new Viewer(canvas, opts);
  live.add(v);
  try {
    await v.load(opts.scene);
  } catch (e) {
    v._teardown();
    throw e;
  }
  return {
    setColorway: (id) => v.setColorway(id),
    setTool: (id) => v.setTool(id),
    loadScene: (url) => v.loadScene(url),
    setView: (az, el) => v.setView(az, el),
    setJoint: (name, degrees) => v.setJoint(name, degrees),
    resize: () => v.resize(),
    destroy: () => v.destroy(),
    on: (type, fn) => v.on(type, fn),
    /** Not part of the contract: what the loop measured, for demos and reports. */
    get stats() {
      return { ...v.stats, phase: v.phase, samples: v.frame, colorway: v.colorway, tool: v.tool, view: { ...v.view } };
    },
  };
}
