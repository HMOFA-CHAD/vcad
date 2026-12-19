#!/usr/bin/env node

/**
 * Bake a static body (no joints) for @vcad/viewer from a GLB: a product shown on its own (a board, a battery, a
 * head), or the body an arm is mounted on with `viewer.addBody` (see ../README.md, "Baking a product scene").
 *
 *   node packages/viewer/scripts/bake_static.mjs IN.glb OUT_DIR \
 *     [--loon PARTS.loon] [--drop REGEX] [--parts PARTS.json] [--explode EXPLODE.json] [--mounts MOUNTS.json] \
 *     [--units mm|m] [--y-up] [--name NAME] [--bake PATH/TO/bake_instanced]
 *
 * - IN.glb: millimetres, Z up (what `vcad export` writes), or say otherwise: `--units m --y-up` for glTF's own
 *   convention (KiCad's `kicad-cli pcb export glb`). Each node's mesh is taken with its node transform.
 * - --loon: the loon file the GLB was exported from. Its `[part "<name>" ... "<material>"]` and
 *   `[material "<name>" r g b metallic roughness]` give each node (named "<part>_i") its material, which
 *   `vcad export` does not carry into the GLB. Without it, the GLB's own materials are used.
 * - --drop: nodes whose name matches are left out (say the humanoid's own arms: `_(la|ra)_i$`).
 * - --parts: `{ "<part>": "<regex on node names>", ... }`. Each part becomes its own instance (its meshes keep
 *   their materials), so the viewer can hide, ghost, explode and label it by name, and scene.json lists it in
 *   `parts`. A node goes to the first part that matches; the rest stay one instance per material.
 * - --explode: `{ "<part | instance>": [dx, dy, dz], ... }` mm at explode t = 1, copied into scene.json `explode`.
 * - --mounts: { "<name>": { "origin": [x, y, z] mm, "rotation": 3 rows (the mounted part's base frame -> this
 *   body), "pose": {...} } }, copied into scene.json `mounts`, where `viewer.bodyMount` and `placeArm(id, { mount })`
 *   read them.
 * - --keep: only nodes whose name matches are kept (the head of a body, baked as a product of its own).
 * - --recentre: move the result so the middle of its footprint, at its lowest point, is the origin (where a
 *   product stands, and the frame a mount places it by); the shift is printed and kept in scene.json `source`.
 * - --bake: the packer, `cargo build --release -p vcad-kernel-raytrace --features gpu --example bake_instanced`
 *   (default: target/release/examples/bake_instanced in this checkout).
 *
 * Writes OUT_DIR/{scene.json, nodes.bin.gz, triangles.bin.gz}: one link.
 */

import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { flags, loonMaterials, materialTable, pack, readGlb, sceneShell } from './lib/bake.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '../../..');
const args = process.argv.slice(2);
const { flag, bool } = flags(args);
const loonPath = flag('--loon');
const dropSrc = flag('--drop');
const dropRe = dropSrc ? new RegExp(dropSrc) : null;
const keepSrc = flag('--keep');
const keepRe = keepSrc ? new RegExp(keepSrc) : null;
const recentre = bool('--recentre');
const partsPath = flag('--parts');
const explodePath = flag('--explode');
const mountsPath = flag('--mounts');
const units = flag('--units', 'mm');
const yUp = bool('--y-up');
const name = flag('--name', 'body');
const bake = flag('--bake', join(root, 'target/release/examples/bake_instanced'));
const [glbPath, outDir] = args;
if (!glbPath || !outDir) {
  console.error('usage: bake_static.mjs IN.glb OUT_DIR [--loon F] [--drop REGEX] [--parts F] [--explode F] [--mounts F] [--units mm|m] [--y-up] [--name N] [--bake BIN]');
  process.exit(2);
}
const json = (p) => (p ? JSON.parse(readFileSync(p, 'utf8')) : null);
const partRes = Object.entries(json(partsPath) ?? {}).map(([part, re]) => [part, new RegExp(re)]);

const loon = loonPath ? loonMaterials(loonPath) : null;
const mats = materialTable();
const instances = new Map(); // instance name -> Map(material index -> tris)
const into = (inst, mi, tris) => {
  const m = instances.get(inst) ?? new Map();
  instances.set(inst, m);
  const t = m.get(mi) ?? [];
  m.set(mi, t);
  for (let i = 0; i < tris.length; i++) t.push(tris[i]);
};
let kept = 0;
let dropped = 0;
for (const node of readGlb(glbPath, { units, yUp })) {
  if ((dropRe && dropRe.test(node.name)) || (keepRe && !keepRe.test(node.name))) {
    dropped++;
    continue;
  }
  kept++;
  const part = partRes.find(([, re]) => re.test(node.name))?.[0];
  for (const prim of node.prims) {
    const m = loon ? loon(node.name) : { key: `glb${prim.material}`, row: prim.row };
    const mi = mats.index(m.key, m.row);
    into(part ?? `${name}-${m.key.replace(/[^\w-]/g, '_')}`, mi, prim.tris);
  }
}
let shift = null;
if (recentre) {
  const lo = [Infinity, Infinity, Infinity];
  const hi = [-Infinity, -Infinity, -Infinity];
  for (const byMat of instances.values()) for (const t of byMat.values()) {
    for (let i = 0; i < t.length; i += 18) for (let c = 0; c < 9; c++) (lo[c % 3] = Math.min(lo[c % 3], t[i + c])), (hi[c % 3] = Math.max(hi[c % 3], t[i + c]));
  }
  shift = [-(lo[0] + hi[0]) / 2, -(lo[1] + hi[1]) / 2, -lo[2]];
  for (const byMat of instances.values()) for (const t of byMat.values()) {
    for (let i = 0; i < t.length; i += 18) for (let c = 0; c < 9; c++) t[i + c] += shift[c % 3];
  }
  console.log(`[bake_static] recentred by [${shift.map((v) => v.toFixed(3)).join(', ')}] mm`);
}
console.log(`[bake_static] ${kept} meshes kept, ${dropped} dropped, ${mats.names.length} materials, ${instances.size} instances`);

const { layout, nodes, triangles } = pack(
  [...instances].map(([inst, byMat]) => ({ name: inst, meshes: [...byMat].map(([material, tris]) => ({ material, tris })) })),
  outDir,
  bake,
);
const scene = {
  ...sceneShell({ name, slabs: { nodes, triangles }, layout, materials: mats.names, rows: mats.rows }),
  source: { glb: glbPath.split('/').pop(), loon: loonPath?.split('/').pop() ?? null, dropped: dropSrc ?? null, kept: keepSrc ?? null, shift },
  links: [{ name, origin: [0, 0, 0] }],
  joints: [],
  instances: layout.map((l) => ({ name: l.name, link: 0, root: l.root, bounds: l.bounds, triangles: l.triangles })),
  mounts: json(mountsPath) ?? {},
};
if (partRes.length) {
  scene.parts = partRes
    .map(([part]) => ({ name: part, instances: layout.filter((l) => l.name.split('#')[0] === part).map((l) => l.name) }))
    .filter((p) => p.instances.length);
}
if (explodePath) scene.explode = json(explodePath);
writeFileSync(join(outDir, 'scene.json'), JSON.stringify(scene, null, 1));
console.log(`[bake_static] ${outDir}: ${layout.length} instances, nodes ${nodes.wire} B, triangles ${triangles.wire} B on the wire`);
