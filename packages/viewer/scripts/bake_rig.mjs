#!/usr/bin/env node

/**
 * Bake an articulated product that is not one serial arm (a quadruped's four legs, a desk robot's neck and arms)
 * for @vcad/viewer, from a GLB of it in its rest pose and a rig that says which nodes ride on which link.
 *
 *   node packages/viewer/scripts/bake_rig.mjs IN.glb RIG.json OUT_DIR [--loon PARTS.loon] [--units mm|m] [--y-up] \
 *     [--bake PATH/TO/bake_instanced]
 *
 * RIG.json:
 *
 *   {
 *     "name": "frog",
 *     "links": [
 *       { "name": "body", "nodes": "^body_" },
 *       { "name": "fl_thigh", "parent": "body", "nodes": "^fl_thigh_",
 *         "joint": "FL_hip", "axis": [0, 1, 0], "origin": [120, 60, 90], "range": [-60, 60], "value": 10 },
 *       ...
 *     ],
 *     "parts": [{ "name": "battery", "instances": ["body"] }],     // optional, as bake_static writes
 *     "explode": { "fl_thigh": [0, 20, 0] },                        // optional
 *     "mounts": { "head": { "origin": [...], "rotation": [[...], [...], [...]] } },   // optional
 *     "motions": { "walk": [{ "FL_hip": 20, "FR_hip": -20 }, { "FL_hip": -20, "FR_hip": 20 }] }   // optional
 *   }
 *
 * - The GLB is the product at rest (every joint at 0), millimetres, Z up unless told otherwise.
 * - `links` in order, parents before children. A node rides on the first link whose `nodes` regex matches its
 *   name; a node no link claims rides on the first link (and is reported).
 * - A link with a `joint` turns about `axis` through `origin` (rest frame, mm) within `range` degrees, and opens at
 *   `value`. Joint names: give each leg's joints distinct prefixes or full names (`FL_hip`, `FL_knee`): the viewer
 *   uses a short name ('J2' for 'J2_sho_pitch') only where no other joint shares it.
 * - `motions`: poses for `viewer.play(name)`, offsets in degrees from the opening pose, by joint name.
 *
 * Writes OUT_DIR/{scene.json, nodes.bin.gz, triangles.bin.gz}: one instance per link.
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
const units = flag('--units', 'mm');
const yUp = bool('--y-up');
const bake = flag('--bake', join(root, 'target/release/examples/bake_instanced'));
const [glbPath, rigPath, outDir] = args;
if (!glbPath || !rigPath || !outDir) {
  console.error('usage: bake_rig.mjs IN.glb RIG.json OUT_DIR [--loon F] [--units mm|m] [--y-up] [--bake BIN]');
  process.exit(2);
}
const rig = JSON.parse(readFileSync(rigPath, 'utf8'));
const links = rig.links.map((l) => ({ ...l, re: l.nodes ? new RegExp(l.nodes) : null }));
const index = new Map(links.map((l, i) => [l.name, i]));
for (const l of links) if (l.parent != null && !index.has(l.parent)) throw new Error(`link "${l.name}": no parent "${l.parent}"`);

const loon = loonPath ? loonMaterials(loonPath) : null;
const mats = materialTable();
const byLink = links.map(() => new Map()); // material -> tris
const unclaimed = [];
for (const node of readGlb(glbPath, { units, yUp })) {
  let k = links.findIndex((l) => l.re?.test(node.name));
  if (k < 0) (k = 0), unclaimed.push(node.name);
  for (const prim of node.prims) {
    const m = loon ? loon(node.name) : { key: `glb${prim.material}`, row: prim.row };
    const mi = mats.index(m.key, m.row);
    const t = byLink[k].get(mi) ?? [];
    byLink[k].set(mi, t);
    for (let i = 0; i < prim.tris.length; i++) t.push(prim.tris[i]);
  }
}
if (unclaimed.length) console.warn(`[bake_rig] ${unclaimed.length} nodes on no link (put on "${links[0].name}"): ${unclaimed.slice(0, 8).join(', ')}${unclaimed.length > 8 ? ', ...' : ''}`);

const { layout, nodes, triangles } = pack(
  links.map((l, k) => ({ name: l.name, meshes: [...byLink[k]].map(([material, tris]) => ({ material, tris })) })),
  outDir,
  bake,
);
const scene = {
  ...sceneShell({ name: rig.name ?? 'rig', slabs: { nodes, triangles }, layout, materials: mats.names, rows: mats.rows }),
  source: { glb: glbPath.split('/').pop(), rig: rigPath.split('/').pop(), loon: loonPath?.split('/').pop() ?? null },
  links: links.map((l) => {
    const out = { name: l.name, parent: l.parent == null ? null : index.get(l.parent), origin: l.origin ?? [0, 0, 0] };
    if (l.joint) Object.assign(out, { joint: l.joint, axis: l.axis, range: l.range ?? [-180, 180] });
    return out;
  }),
  joints: links.flatMap((l, k) => (l.joint ? [{ name: l.joint, link: k, range: l.range ?? [-180, 180], value: l.value ?? 0 }] : [])),
  instances: layout.map((l) => ({ name: l.name, link: index.get(l.name.split('#')[0]), root: l.root, bounds: l.bounds, triangles: l.triangles })),
  mounts: rig.mounts ?? {},
};
for (const key of ['parts', 'explode', 'motions', 'actuators', 'slides', 'camera']) if (rig[key]) scene[key] = rig[key];
writeFileSync(join(outDir, 'scene.json'), JSON.stringify(scene, null, 1));
console.log(`[bake_rig] ${outDir}: ${links.length} links, ${scene.joints.length} joints, nodes ${nodes.wire} B, triangles ${triangles.wire} B on the wire`);
