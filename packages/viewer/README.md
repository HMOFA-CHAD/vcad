# @vcad/viewer

vcad's WebGPU path tracer in a browser, as two static files:

- `dist/viewer.js`: one ES module, no imports, no bundler needed
- `dist/viewer_bg.wasm`: fetched by `viewer.js` from beside itself

It traces a *baked scene*: triangle and BVH slabs packed ahead of time, plus a
`scene.json` that says how the links hang together. There is no kernel in the
bundle; nothing is tessellated in the browser. Moving a joint, changing the
colourway or mounting a tool rewrites a few hundred bytes of one GPU buffer.

```html
<canvas id="arm" style="width: 100%; aspect-ratio: 6 / 5"></canvas>
<script type="module">
  import { supported, createViewer } from '/viewer/viewer.js';
  if (await supported()) {
    const viewer = await createViewer(document.getElementById('arm'), {
      scene: '/scenes/lymb/pro/scene.json',
      colorway: 'black',
      tool: 'gryp',
    });
    viewer.on('settled', () => console.log('picture is done'));
  }
</script>
```

## API

| | |
|---|---|
| `supported(): Promise<boolean>` | True only if WebGPU is there *and* an adapter and a device come up *and* the tracer's pipeline builds on it. The first call on a machine compiles the shader; call it early. |
| `createViewer(canvas, { scene, colorway?, tool?, orbit? }): Promise<Viewer>` | `scene` is the URL of a `scene.json`. `orbit` (default `true`): pointer or touch drag orbits about the scene's target, clamped in elevation; no zoom, no pan. Rejects if WebGPU, the device or the scene fails. |
| `viewer.setColorway(id)` | One of the scene's `colorways`. |
| `viewer.setTool(id \| null)` | One of the scene's `tools`, or `null` for the bare flange. The tool's chunk is fetched the first time it is asked for; the arm is not refetched. |
| `viewer.loadScene(url): Promise<boolean>` | Swap the scene, keep the camera (and the colourway and tool, where the new scene has them). Never rejects: `false` plus a non-fatal `error` event if the scene could not be loaded, and the old one stays up. |
| `viewer.setView(azimuthDeg, elevationDeg)` | Elevation is clamped to the scene's range. |
| `viewer.setJoint(name, degrees)` | Clamped to the joint's range in the manifest. `name` is the joint's full name (`J2_sho_pitch`) or its prefix (`J2`). |
| `viewer.resize()` | Re-read the canvas's CSS size. A `ResizeObserver` already calls it; this is for the cases one misses. |
| `viewer.destroy()` | Stop, drop listeners and GPU resources. |
| `viewer.on('ready' \| 'settled' \| 'error', fn)` | `ready`: the first frame of the current scene is on the canvas (again after each `loadScene`; a listener added late still hears it). `settled`: the picture is done. Returns a function that removes the listener. |

Behaviour worth knowing:

- **Draft, settle, stop.** While the pointer is down or something changed, it
  traces 1 sample per pass at a reduced size picked to keep a pass near 26 ms.
  Once nothing has changed for 140 ms it accumulates 64 samples at a larger
  size (picked from the measured cost so the settle takes a few seconds at
  most, capped at 0.7 MP and stretched onto the canvas), emits `settled`, and schedules nothing more until
  the next change. A change made from outside (a tool, a colour) puts four
  samples into the first frame it shows; a stream of them (a joint on a
  slider) is treated like a drag. Nothing ever moves on its own, so `prefers-reduced-motion`
  needs no special case.
- **After `createViewer` resolves nothing throws.** `setTool`, `loadScene`,
  and the rest report problems as `error` events. The event's payload is an
  `Error` with a boolean `fatal`: `true` means the device is gone and the
  canvas has been left blank (make a new viewer); `false` means the call
  failed and the picture is as it was (a tool chunk that 404s, say).
- An unknown colourway, tool or joint name is a `console.warn` and no change.
- The canvas gets `touch-action: pan-y`, so a vertical swipe still scrolls the
  page and a horizontal one orbits.
- `viewer.stats` (not part of the contract) holds what the loop last
  measured: draft pass time and size, settle time and size.

## Scene format

`scene.json` (`format: "vcad-viewer-scene"`, `version: 1`), millimetres, Z up:

| key | |
|---|---|
| `slabs.nodes`, `slabs.triangles` | `{ url, bytes, capacity, stride, filter }`. The file holds the first `bytes` of the slab; `capacity` is the size with every tool loaded. Files are gzip (sniffed by magic, so a host that already sets `Content-Encoding` works too); `filter: "shuffle"` means the bytes are transposed by `stride` (byte 0 of every record, then byte 1, ...), which is what makes float records compress. |
| `links` | `{ name, parent, origin, joint?, axis?, range? }`: each joint turns its link about `axis` through `origin`, both in the rest pose, and the chain composes parent first. |
| `joints` | `{ name, link, range: [lo, hi] degrees, value }`; `value` is the pose the scene opens in. |
| `instances` | `{ name, link, root, bounds, tool? }`: one BLAS each. `tool: "<id>"` shows only while that tool is mounted, `tool: null` only while none is. |
| `materials`, `colorways`, `defaultColorway` | Material names, and per colourway one row per material: `[r, g, b, metallic, roughness, clearcoat, clearcoat_roughness, sheen]` (linear). |
| `tools` | `{ id: { nodes, triangles } }`, each `{ url, bytes, offset, stride, filter }`: bytes to write into the slab at `offset`. |
| `mount` | The tool mount: `{ link, origin, rotation }`, the frame a tool's geometry was placed in on that link. |
| `camera` | `{ target, distance, fov, aspect, azimuth, elevation, elevationRange }` |
| `look` | Backdrop gradient, area lights, path depth, firefly clamp. |

The slabs are the tracer's own GPU layout (`vcad-kernel-raytrace`'s
`GpuScene::instanced`): 48-byte BVH nodes, with a header and two records per
instance at the front, and 64-byte triangles. The header's spare word is the
*material base*, added to every triangle's material index, which is how a
colourway is one 48-byte write.

## Building

```bash
node packages/viewer/scripts/build.mjs                      # -> packages/viewer/dist
node packages/viewer/scripts/build.mjs --copy-to DIR        # and copy both files into DIR
```

Needs `wasm-pack` and the wasm32 target. The script refuses to ship if a
kernel crate has crept into the wasm crate's dependency tree. `dist/` is not
checked in.

## Baking

A scene is baked in two steps: something that knows the model writes triangle
soup per rigid link, and `bake_instanced` (an example in
`vcad-kernel-raytrace`) packs it.

```bash
cargo build --release -p vcad --bin vcad
cargo build --release -p vcad-kernel-raytrace --features gpu --example bake_instanced
```

`bake_instanced DIR` reads `DIR/parts.txt`:

```
instance base
mesh base-0.tri 0        # file, material index
mesh base-1.tri 3
instance turret
...
```

where a `.tri` file is little-endian `f32`, 18 per triangle (three corners,
then a shading normal per corner). It writes `nodes.bin`, `triangles.bin` and
`layout.txt` (where each instance's BLAS and triangles landed). A BLAS that
comes out deeper than the shader's 64-entry stack is split into two instances.

`bake/bake_lymb.py` is the driver for the Lymb arms. It reads the arm's own
generator (the `rose` repo's `arm/`, copied first: nothing is written there)
for the links at q = 0, the FK table, the joint ranges and the materials;
tessellates with `vcad export`; welds and computes crease-angle normals; packs;
cuts the tools' BLASes off the end into their own files; and writes
`scene.json`.

```bash
uv run -q --with numpy --with scipy --with trimesh --with manifold3d \
    python packages/viewer/bake/bake_lymb.py OUT [--only pro mini] [--work DIR]
```

`OUT/pro` and `OUT/mini` are what a site serves. `LYMB_ARM_DIR` and
`LYMB_TOOL_DIR` point it at the rose checkouts (the defaults are the worktrees
it was written against); the commits it read are recorded in `scene.json`
under `source`.

## Demo

```bash
node packages/viewer/scripts/build.mjs
uv run ... python packages/viewer/bake/bake_lymb.py packages/viewer/scenes/lymb
node packages/viewer/scripts/serve.mjs       # http://localhost:4178/demo/
```

`scenes/` is not checked in. WebGPU needs a secure context: `localhost` is
one, a LAN address is not, so a phone needs HTTPS in front of the server.
