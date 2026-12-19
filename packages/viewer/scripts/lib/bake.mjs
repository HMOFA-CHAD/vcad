/**
 * What bake_static.mjs and bake_rig.mjs share: reading a GLB into triangle soup per node and material, the
 * loon file's materials, and packing instances with `bake_instanced` into a viewer scene's slabs.
 */

import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { gzipSync } from 'node:zlib';

/** Command-line flags: `flag(name, default)` takes `--name value` out of `args`; `multi(name)` every one of them. */
export function flags(args) {
  const flag = (name, dflt) => {
    const i = args.indexOf(name);
    if (i < 0) return dflt;
    const v = args[i + 1];
    args.splice(i, 2);
    return v;
  };
  const bool = (name) => {
    const i = args.indexOf(name);
    if (i < 0) return false;
    args.splice(i, 1);
    return true;
  };
  return { flag, bool };
}

const mul4 = (a, b) => {
  const o = new Array(16).fill(0);
  for (let c = 0; c < 4; c++) for (let r = 0; r < 4; r++) for (let k = 0; k < 4; k++) o[c * 4 + r] += a[k * 4 + r] * b[c * 4 + k];
  return o;
};
const localOf = (nd) => {
  if (nd.matrix) return nd.matrix;
  const [x, y, z, w] = nd.rotation ?? [0, 0, 0, 1];
  const [sx, sy, sz] = nd.scale ?? [1, 1, 1];
  const [tx, ty, tz] = nd.translation ?? [0, 0, 0];
  return [
    (1 - 2 * (y * y + z * z)) * sx, 2 * (x * y + z * w) * sx, 2 * (x * z - y * w) * sx, 0,
    2 * (x * y - z * w) * sy, (1 - 2 * (x * x + z * z)) * sy, 2 * (y * z + x * w) * sy, 0,
    2 * (x * z + y * w) * sz, 2 * (y * z - x * w) * sz, (1 - 2 * (x * x + y * y)) * sz, 0,
    tx, ty, tz, 1,
  ];
};
const xf = (m, p, w) => [0, 1, 2].map((r) => m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + w * m[12 + r]);
const unit = (v) => {
  const l = Math.hypot(v[0], v[1], v[2]) || 1;
  return [v[0] / l, v[1] / l, v[2] / l];
};

/**
 * Every mesh node of a GLB, world-placed: `[{ name, prims: [{ material (GLB index or -1), row (its PBR row), tris
 * (18 f32 a triangle: corners, then a normal per corner) }] }]`. `units`: 'mm' (what `vcad export` writes, the
 * default) or 'm' (glTF's own, KiCad's); `yUp`: the file is glTF's Y up (turned to Z up).
 */
export function readGlb(path, { units = 'mm', yUp = false } = {}) {
  const buf = readFileSync(path);
  const ab = buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
  const dv = new DataView(ab);
  if (dv.getUint32(0, true) !== 0x46546c67) throw new Error(`${path}: not a GLB`);
  let doc = null;
  let bin = null;
  for (let at = 12; at < ab.byteLength; ) {
    const len = dv.getUint32(at, true);
    const type = dv.getUint32(at + 4, true);
    if (type === 0x4e4f534a) doc = JSON.parse(new TextDecoder().decode(new Uint8Array(ab, at + 8, len)));
    else if (type === 0x004e4942) bin = ab.slice(at + 8, at + 8 + len);
    at += 8 + len;
  }
  const access = (k) => {
    const a = doc.accessors[k];
    const v = doc.bufferViews[a.bufferView];
    const n = { SCALAR: 1, VEC3: 3 }[a.type];
    const T = { 5121: Uint8Array, 5123: Uint16Array, 5125: Uint32Array, 5126: Float32Array }[a.componentType];
    const off = (v.byteOffset ?? 0) + (a.byteOffset ?? 0);
    const stride = v.byteStride ? v.byteStride / T.BYTES_PER_ELEMENT : n;
    const src = new T(bin, off, (a.count - 1) * stride + n);
    return (i) => (n === 1 ? src[i * stride] : [src[i * stride], src[i * stride + 1], src[i * stride + 2]]);
  };
  const row = (mi) => {
    const m = doc.materials?.[mi];
    const pbr = m?.pbrMetallicRoughness ?? {};
    const [r, g, b] = pbr.baseColorFactor ?? [0.6, 0.6, 0.6];
    return [r, g, b, pbr.metallicFactor ?? 0, pbr.roughnessFactor ?? 0.5, 0, 0, 0];
  };
  const k = units === 'm' ? 1000 : 1;
  // Y up -> Z up: (x, y, z) -> (x, -z, y), and metres -> mm.
  const root = yUp ? [k, 0, 0, 0, 0, 0, k, 0, 0, -k, 0, 0, 0, 0, 0, 1] : [k, 0, 0, 0, 0, k, 0, 0, 0, 0, k, 0, 0, 0, 0, 1];
  const out = [];
  const walk = (i, parent) => {
    const nd = doc.nodes[i];
    const m = mul4(parent, localOf(nd));
    if (nd.mesh != null) {
      const prims = [];
      for (const prim of doc.meshes[nd.mesh].primitives) {
        if ((prim.mode ?? 4) !== 4) continue;
        const P = access(prim.attributes.POSITION);
        const N = prim.attributes.NORMAL != null ? access(prim.attributes.NORMAL) : null;
        const I = prim.indices != null ? access(prim.indices) : (j) => j;
        const count = prim.indices != null ? doc.accessors[prim.indices].count : doc.accessors[prim.attributes.POSITION].count;
        const tris = [];
        for (let t = 0; t + 2 < count; t += 3) {
          const c = [0, 1, 2].map((e) => xf(m, P(I(t + e)), 1));
          const e1 = [c[1][0] - c[0][0], c[1][1] - c[0][1], c[1][2] - c[0][2]];
          const e2 = [c[2][0] - c[0][0], c[2][1] - c[0][1], c[2][2] - c[0][2]];
          const flat = unit([e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]]);
          if (!Number.isFinite(flat[0]) || (flat[0] === 0 && flat[1] === 0 && flat[2] === 0)) continue;
          const n = [0, 1, 2].map((e) => (N ? unit(xf(m, N(I(t + e)), 0)) : flat));
          tris.push(...c[0], ...c[1], ...c[2], ...n[0], ...n[1], ...n[2]);
        }
        prims.push({ material: prim.material ?? -1, row: row(prim.material), tris });
      }
      out.push({ name: nd.name ?? `node${i}`, prims });
    }
    for (const ch of nd.children ?? []) walk(ch, m);
  };
  for (const i of doc.scenes?.[doc.scene ?? 0]?.nodes ?? doc.nodes.map((_, j) => j)) walk(i, root);
  return out;
}

/**
 * A loon file's materials: `material(partName)` -> `{ key, row }`, from its `[part "<name>" ... "<material>"]` and
 * `[material "<name>" r g b metallic roughness]`. A GLB node named "<part>_i" is part "<part>".
 */
export function loonMaterials(path) {
  const loon = readFileSync(path, 'utf8');
  const mats = new Map();
  const partMat = new Map();
  for (const m of loon.matchAll(/\[material "([^"]+)"((?:\s+[-\d.eE]+)+)\]/g)) mats.set(m[1], m[2].trim().split(/\s+/).map(Number));
  for (const m of loon.matchAll(/\[part "([^"]+)"[^\n]*"([^"]+)"\]/g)) partMat.set(m[1], m[2]);
  return (nodeName) => {
    const key = partMat.get(nodeName.replace(/_i$/, '')) ?? 'unknown';
    const v = mats.get(key) ?? mats.get(key.replace(/^cx:/, ''));
    const [r, g, b, metallic = 0, roughness = 0.5] = v ?? [0.5, 0.5, 0.5];
    return { key, row: [r, g, b, metallic, roughness, 0, 0, 0] };
  };
}

/** A material table that grows as keys are met: `index(key, row)`, then `names` / `rows`. */
export function materialTable() {
  const names = [];
  const rows = [];
  return {
    names,
    rows,
    index(key, row) {
      let k = names.indexOf(key);
      if (k < 0) {
        k = names.length;
        names.push(key);
        rows.push(row);
      }
      return k;
    },
  };
}

/**
 * Pack `instances` (`[{ name, meshes: [{ tris: number[], material }] }]`, empty ones skipped) with bake_instanced
 * into OUT_DIR/{nodes,triangles}.bin.gz. Returns `{ layout: [{ name, root, triangles, bounds }], nodes, triangles }`
 * (slab descriptors for scene.json). A BLAS deeper than the shader's stack comes back split as "<name>#1".
 */
export function pack(instances, outDir, bake) {
  const work = mkdtempSync(join(tmpdir(), 'vcad-bake-'));
  let parts = '';
  let f = 0;
  for (const inst of instances) {
    const meshes = inst.meshes.filter((m) => m.tris.length);
    if (!meshes.length) continue;
    parts += `instance ${inst.name}\n`;
    for (const m of meshes) {
      const file = `m${f++}.tri`;
      writeFileSync(join(work, file), Buffer.from(new Float32Array(m.tris).buffer));
      parts += `mesh ${file} ${m.material}\n`;
    }
  }
  writeFileSync(join(work, 'parts.txt'), parts);
  const r = spawnSync(bake, [work], { encoding: 'utf8' });
  if (r.status !== 0) {
    console.error(r.stdout, r.stderr);
    throw new Error(`${bake} failed`);
  }
  const layout = readFileSync(join(work, 'layout.txt'), 'utf8').trim().split('\n').map((l) => {
    const w = l.split(/\s+/);
    const at = (k) => w.indexOf(k);
    return {
      name: w[1],
      root: Number(w[at('root') + 1]),
      triangles: Number(w[at('tris') + 2]),
      bounds: [w.slice(at('lo') + 1, at('lo') + 4).map(Number), w.slice(at('hi') + 1, at('hi') + 4).map(Number)],
    };
  });
  const shuffle = (bytes, stride) => {
    const n = bytes.length / stride;
    const out = Buffer.alloc(bytes.length);
    for (let b = 0; b < stride; b++) for (let i = 0; i < n; i++) out[b * n + i] = bytes[i * stride + b];
    return out;
  };
  mkdirSync(outDir, { recursive: true });
  const slab = (file, stride) => {
    const bytes = readFileSync(join(work, file));
    const gz = gzipSync(shuffle(bytes, stride), { level: 9 });
    writeFileSync(join(outDir, `${file}.gz`), gz);
    return { url: `${file}.gz`, bytes: bytes.length, stride, filter: 'shuffle', wire: gz.length, capacity: bytes.length };
  };
  const nodes = slab('nodes.bin', 48);
  const triangles = slab('triangles.bin', 64);
  rmSync(work, { recursive: true, force: true });
  return { layout, nodes, triangles };
}

/** The bounds of a layout's instances, its centre and diagonal: for a default camera. */
export function boundsOf(layout) {
  const lo = [Infinity, Infinity, Infinity];
  const hi = [-Infinity, -Infinity, -Infinity];
  for (const l of layout) for (let k = 0; k < 3; k++) (lo[k] = Math.min(lo[k], l.bounds[0][k])), (hi[k] = Math.max(hi[k], l.bounds[1][k]));
  return { lo, hi, centre: lo.map((v, k) => (v + hi[k]) / 2), diag: Math.hypot(hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]) };
}

/** The scene.json fields every bake writes the same way. */
export function sceneShell({ name, slabs, layout, materials, rows }) {
  const b = boundsOf(layout);
  return {
    format: 'vcad-viewer-scene',
    version: 1,
    name,
    units: 'mm',
    slabs,
    materials,
    colorways: { default: rows },
    defaultColorway: 'default',
    tools: {},
    camera: { target: b.centre, distance: b.diag * 1.4, fov: 34, aspect: 1.2, azimuth: -35, elevation: 12, elevationRange: [0, 70] },
    look: { theme: 1, background: 0, ground: true, maxDepth: 6, fireflyClamp: 12 },
  };
}
