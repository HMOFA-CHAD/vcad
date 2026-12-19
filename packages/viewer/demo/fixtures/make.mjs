#!/usr/bin/env node

/**
 * Stand-in products for the viewer's demo pages: plain boxes and cylinders, NOT the products. They exist so the
 * staging calls (hide, ghost, focus, explode, mounts, several chains) can be shown and checked before the real
 * bakes exist. Writes GLBs (mm, Z up) and the bake inputs next to them, then bakes them into ../../scenes/fixtures/:
 *
 *   node packages/viewer/demo/fixtures/make.mjs [--bake PATH/TO/bake_instanced]
 *
 * - board: a 64 x 44 mm controller board (pcb, mcu, two drivers, two connectors) with a `hat` mount.
 * - hat: a 56 x 40 mm compute board with a lidded SoC and a heatsink, to sit on the board's `hat` mount.
 * - pack: a 150 x 70 x 42 mm battery pack.
 * - desk: a 1200 x 600 desk, top at 740 mm, with a `top` mount (where Skul lands).
 * - quad: a quadruped, 4 legs x (hip pitch, knee), with a `walk` motion: bake_rig.mjs.
 * - chuk: a tool body with a lock ring on a `turn` slide (an eighth of a turn): bake_rig.mjs.
 */

import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const pkg = resolve(here, '../..');
const out = join(pkg, 'scenes/fixtures');
const src = join(out, 'src');
mkdirSync(src, { recursive: true });
const bakeAt = process.argv.indexOf('--bake');
const bakeArgs = bakeAt > 0 ? ['--bake', process.argv[bakeAt + 1]] : [];

// ---- meshes: [positions, normals, indices]
function box([x0, y0, z0], [x1, y1, z1]) {
  const P = [];
  const N = [];
  const I = [];
  const face = (n, c) => {
    const b = P.length / 3;
    for (const p of c) P.push(...p), N.push(...n);
    I.push(b, b + 1, b + 2, b, b + 2, b + 3);
  };
  face([0, 0, 1], [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]]);
  face([0, 0, -1], [[x0, y0, z0], [x0, y1, z0], [x1, y1, z0], [x1, y0, z0]]);
  face([1, 0, 0], [[x1, y0, z0], [x1, y1, z0], [x1, y1, z1], [x1, y0, z1]]);
  face([-1, 0, 0], [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]]);
  face([0, 1, 0], [[x0, y1, z0], [x0, y1, z1], [x1, y1, z1], [x1, y1, z0]]);
  face([0, -1, 0], [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]]);
  return { P, N, I };
}

// A cylinder along `axis` ('x' | 'y' | 'z') through `c`, radius r, length h (centred on c).
function cyl(c, r, h, axis = 'z', seg = 40) {
  const P = [];
  const N = [];
  const I = [];
  const map = ([u, v, w]) => (axis === 'z' ? [u, v, w] : axis === 'x' ? [w, u, v] : [v, w, u]);
  const at = (p) => map(p).map((x, k) => x + c[k]);
  for (let i = 0; i <= seg; i++) {
    const a = (2 * Math.PI * i) / seg;
    const [u, v] = [Math.cos(a), Math.sin(a)];
    P.push(...at([r * u, r * v, -h / 2]), ...at([r * u, r * v, h / 2]));
    N.push(...map([u, v, 0]), ...map([u, v, 0]));
  }
  for (let i = 0; i < seg; i++) I.push(2 * i, 2 * i + 2, 2 * i + 1, 2 * i + 1, 2 * i + 2, 2 * i + 3);
  for (const s of [-1, 1]) {
    const b = P.length / 3;
    P.push(...at([0, 0, (s * h) / 2]));
    N.push(...map([0, 0, s]));
    for (let i = 0; i <= seg; i++) {
      const a = (2 * Math.PI * i) / seg;
      P.push(...at([r * Math.cos(a), r * Math.sin(a), (s * h) / 2]));
      N.push(...map([0, 0, s]));
    }
    for (let i = 0; i < seg; i++) I.push(...(s > 0 ? [b, b + 1 + i, b + 2 + i] : [b, b + 2 + i, b + 1 + i]));
  }
  return { P, N, I };
}

const merge = (...ms) => {
  const o = { P: [], N: [], I: [] };
  for (const m of ms) {
    const b = o.P.length / 3;
    o.P.push(...m.P);
    o.N.push(...m.N);
    o.I.push(...m.I.map((i) => i + b));
  }
  return o;
};

// ---- GLB: one node per [name, mesh, material]
const MATS = {
  pcb: [0.05, 0.16, 0.09, 0, 0.45],
  pcbDark: [0.03, 0.035, 0.05, 0, 0.45],
  chip: [0.02, 0.02, 0.022, 0, 0.35],
  metal: [0.75, 0.75, 0.74, 1, 0.3],
  gold: [0.9, 0.7, 0.35, 1, 0.3],
  connector: [0.85, 0.78, 0.55, 0, 0.5],
  shell: [0.06, 0.055, 0.05, 0, 0.55],
  orange: [0.95, 0.35, 0.05, 0, 0.45],
  rubber: [0.02, 0.02, 0.02, 0, 0.8],
  alu: [0.55, 0.56, 0.58, 1, 0.38],
};
function glb(nodes, file) {
  const mats = [...new Set(nodes.map((n) => n[2]))];
  const chunks = [];
  const views = [];
  const accessors = [];
  let off = 0;
  const add = (arr, Type, target) => {
    const b = Buffer.from(new Type(arr).buffer);
    views.push({ buffer: 0, byteOffset: off, byteLength: b.length, target });
    chunks.push(b);
    off += b.length;
    const pad = (4 - (off % 4)) % 4;
    if (pad) chunks.push(Buffer.alloc(pad)), (off += pad);
    return views.length - 1;
  };
  const meshes = nodes.map(([, m, mat]) => {
    const pv = add(m.P, Float32Array, 34962);
    const lo = [0, 1, 2].map((k) => Math.min(...m.P.filter((_, i) => i % 3 === k)));
    const hi = [0, 1, 2].map((k) => Math.max(...m.P.filter((_, i) => i % 3 === k)));
    accessors.push({ bufferView: pv, componentType: 5126, count: m.P.length / 3, type: 'VEC3', min: lo, max: hi });
    const nv = add(m.N, Float32Array, 34962);
    accessors.push({ bufferView: nv, componentType: 5126, count: m.N.length / 3, type: 'VEC3' });
    const iv = add(m.I, Uint32Array, 34963);
    accessors.push({ bufferView: iv, componentType: 5125, count: m.I.length, type: 'SCALAR' });
    const a = accessors.length;
    return { primitives: [{ attributes: { POSITION: a - 3, NORMAL: a - 2 }, indices: a - 1, material: mats.indexOf(mat) }] };
  });
  const doc = {
    asset: { version: '2.0', generator: 'vcad viewer demo fixtures (stand-ins)' },
    scene: 0,
    scenes: [{ nodes: nodes.map((_, i) => i) }],
    nodes: nodes.map(([name], i) => ({ name, mesh: i })),
    meshes,
    materials: mats.map((m) => {
      const [r, g, b, metal, rough] = MATS[m];
      return { name: m, pbrMetallicRoughness: { baseColorFactor: [r, g, b, 1], metallicFactor: metal, roughnessFactor: rough } };
    }),
    accessors,
    bufferViews: views,
    buffers: [{ byteLength: off }],
  };
  let json = Buffer.from(JSON.stringify(doc));
  json = Buffer.concat([json, Buffer.alloc((4 - (json.length % 4)) % 4, 0x20)]);
  const bin = Buffer.concat(chunks);
  const head = Buffer.alloc(12);
  head.writeUInt32LE(0x46546c67, 0);
  head.writeUInt32LE(2, 4);
  head.writeUInt32LE(12 + 8 + json.length + 8 + bin.length, 8);
  const ch = (len, type) => {
    const b = Buffer.alloc(8);
    b.writeUInt32LE(len, 0);
    b.writeUInt32LE(type, 4);
    return b;
  };
  writeFileSync(file, Buffer.concat([head, ch(json.length, 0x4e4f534a), json, ch(bin.length, 0x004e4942), bin]));
}
const json = (name, v) => writeFileSync(join(src, name), JSON.stringify(v, null, 1));

// ---- board: 64 x 44 x 1.6, standing on the floor
const B = { w: 64, d: 44, t: 1.6 };
glb([
  ['pcb', box([-B.w / 2, -B.d / 2, 0], [B.w / 2, B.d / 2, B.t]), 'pcb'],
  ['mcu', box([-8, -6, B.t], [8, 10, B.t + 1.4]), 'chip'],
  ['driver_a', box([-27, -18, B.t], [-15, -8, B.t + 1.1]), 'chip'],
  ['driver_b', box([15, -18, B.t], [27, -8, B.t + 1.1]), 'chip'],
  ['conn_power', box([-31, 10, B.t], [-17, 21, B.t + 8]), 'connector'],
  ['conn_bus', box([17, 12, B.t], [31, 21, B.t + 6]), 'connector'],
  ['standoffs', merge(...[[-28, -18], [28, -18], [-28, 18], [28, 18]].map(([x, y]) => cyl([x, y, B.t + 5], 2.2, 10))), 'metal'],
], join(src, 'board.glb'));
json('board-parts.json', { pcb: '^pcb$', mcu: '^mcu$', drivers: '^driver_', connectors: '^conn_', standoffs: '^standoffs$' });
json('board-explode.json', { mcu: [0, 0, 10], drivers: [0, 0, 7], connectors: [0, 0, 14], standoffs: [0, 0, 20] });
json('board-mounts.json', { hat: { origin: [0, 0, B.t + 10], rotation: [[1, 0, 0], [0, 1, 0], [0, 0, 1]] } });

// ---- hat: 56 x 40 compute board
glb([
  ['pcb', box([-28, -20, 0], [28, 20, 1.6]), 'pcbDark'],
  ['soc', box([-10, -9, 1.6], [10, 11, 3.2]), 'metal'],
  ['ram', merge(box([14, -12, 1.6], [24, 0, 2.8]), box([14, 3, 1.6], [24, 15, 2.8])), 'chip'],
  ['heatsink', merge(...Array.from({ length: 7 }, (_, i) => box([-10 + i * 3.2, -9, 3.2], [-8.6 + i * 3.2, 11, 12]))), 'alu'],
  ['b2b', box([-26, -18, 1.6], [-14, -14, 4]), 'gold'],
], join(src, 'hat.glb'));
json('hat-parts.json', { pcb: '^pcb$', soc: '^soc$', ram: '^ram$', heatsink: '^heatsink$', b2b: '^b2b$' });
json('hat-explode.json', { heatsink: [0, 0, 16], soc: [0, 0, 7] });

// ---- pack: 150 x 70 x 42
glb([
  ['shell', box([-75, -35, 0], [75, 35, 42]), 'shell'],
  ['stripe', box([-75.2, -35.2, 30], [75.2, 35.2, 34]), 'orange'],
  ['terminals', merge(cyl([60, -15, 44], 4, 4), cyl([60, 15, 44], 4, 4)), 'gold'],
], join(src, 'pack.glb'));
json('pack-parts.json', { shell: '^shell$', stripe: '^stripe$', terminals: '^terminals$' });

// ---- quad: body 320 x 170 x 90 at z 230..320, legs at the corners
const legs = [['fl', 1, 1], ['fr', 1, -1], ['hl', -1, 1], ['hr', -1, -1]];
const hipZ = 250;
const nodes = [['body_shell', box([-160, -70, 230], [160, 70, 320]), 'shell'], ['body_stripe', box([-160.5, -70.5, 296], [160.5, 70.5, 304]), 'orange'], ['body_pack', box([-100, -40, 320], [60, 40, 332]), 'alu']];
const links = [{ name: 'body', nodes: '^body_' }];
for (const [id, sx, sy] of legs) {
  const x = sx * 120;
  const y = sy * 95;
  nodes.push([`${id}_thigh`, merge(cyl([x, y, hipZ], 28, 34, 'y'), box([x - 14, y - 12, hipZ - 120], [x + 14, y + 12, hipZ])), 'alu']);
  nodes.push([`${id}_shin`, merge(cyl([x, y, hipZ - 120], 20, 30, 'y'), box([x - 9, y - 9, 28], [x + 9, y + 9, hipZ - 120])), 'shell']);
  nodes.push([`${id}_foot`, cyl([x, y, 14], 16, 28, 'y'), 'rubber']);
  const up = id.toUpperCase();
  links.push({ name: `${id}_thigh`, parent: 'body', nodes: `^${id}_thigh$`, joint: `${up}_hip`, axis: [0, 1, 0], origin: [x, y, hipZ], range: [-70, 70], value: sx * -18 });
  links.push({ name: `${id}_shin`, parent: `${id}_thigh`, nodes: `^${id}_(shin|foot)$`, joint: `${up}_knee`, axis: [0, 1, 0], origin: [x, y, hipZ - 120], range: [-120, 120], value: sx * 34 });
}
glb(nodes, join(src, 'quad.glb'));
const step = (a, b) => ({ FL_hip: a, HR_hip: a, FR_hip: b, HL_hip: b, FL_knee: -a * 0.6, HR_knee: a * 0.6, FR_knee: -b * 0.6, HL_knee: b * 0.6 });
json('quad-rig.json', {
  name: 'quad',
  links,
  parts: [{ name: 'body', instances: ['body'] }],
  explode: { body: [0, 0, 60] },
  motions: { walk: [step(16, -16), step(-16, 16)], sit: [{ HL_hip: 40, HR_hip: 40, HL_knee: -70, HR_knee: -70 }] },
  mounts: { pack: { origin: [-20, 0, 275], rotation: [[1, 0, 0], [0, 1, 0], [0, 0, 1]] } },
});

// ---- desk: 1200 x 600, top at 740, with a `top` mount at the middle of the top
glb([
  ['top', box([-600, -300, 715], [600, 300, 740]), 'alu'],
  ['legs', merge(...[[-560, -260], [560, -260], [-560, 260], [560, 260]].map(([x, y]) => box([x - 20, y - 20, 0], [x + 20, y + 20, 715]))), 'shell'],
], join(src, 'desk.glb'));
json('desk-mounts.json', { top: { origin: [0, 0, 740], rotation: [[1, 0, 0], [0, 1, 0], [0, 0, 1]] } });

// ---- chuk: a tool body with a bayonet lock ring that turns an eighth of a turn (a `turn` slide, not a joint)
const lugs = [0, 90, 180, 270].map((a) => {
  const [c, sn] = [Math.cos((a * Math.PI) / 180), Math.sin((a * Math.PI) / 180)];
  return box([c * 36 - 4, sn * 36 - 4, 40], [c * 36 + 4, sn * 36 + 4, 50]);
});
glb([
  ['body', merge(cyl([0, 0, 20], 26, 40), cyl([0, 0, 65], 18, 30)), 'alu'],
  ['lock', merge(cyl([0, 0, 45], 32, 10), ...lugs), 'orange'],
], join(src, 'chuk.glb'));
json('chuk-rig.json', {
  name: 'chuk',
  links: [{ name: 'body', nodes: '^body$' }, { name: 'lock', parent: 'body', nodes: '^lock$' }],
  parts: [{ name: 'body', instances: ['body'] }, { name: 'lock', instances: ['lock'] }],
  slides: [{ name: 'lock', unit: 'deg', range: [0, 45], value: 0, moves: [{ instance: 'lock', axis: [0, 0, 1], origin: [0, 0, 0], turn: true }] }],
});

// ---- bake
const run = (script, ...a) => {
  const r = spawnSync('node', [join(pkg, 'scripts', script), ...a, ...bakeArgs], { stdio: 'inherit' });
  if (r.status !== 0) process.exit(r.status ?? 1);
};
for (const name of ['board', 'hat', 'pack', 'desk']) {
  const extra = [];
  for (const k of ['parts', 'explode', 'mounts']) {
    const f = join(src, `${name}-${k}.json`);
    if (existsSync(f)) extra.push(`--${k}`, f);
  }
  run('bake_static.mjs', join(src, `${name}.glb`), join(out, name), '--name', name, ...extra);
}
run('bake_rig.mjs', join(src, 'quad.glb'), join(src, 'quad-rig.json'), join(out, 'quad'));
run('bake_rig.mjs', join(src, 'chuk.glb'), join(src, 'chuk-rig.json'), join(out, 'chuk'));

