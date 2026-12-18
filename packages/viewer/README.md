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
| `createViewer(canvas, { scene, colorway?, tool?, orbit?, grab?, studio? }): Promise<Viewer>` | `scene` is the URL of a `scene.json`. `studio`: `'dark'` or `'light'` for the studio look (below); omitted, the scene's own `look`. `hdr` (default `'auto'`): on a display that reports `(dynamic-range: high)`, an extended-range canvas whose highlights reach past SDR white (headroom 2); `false` keeps SDR, a number sets the headroom. `orbit` (default `true`): pointer or touch drag orbits about the scene's target, clamped in elevation; no zoom, no pan. `grab` (default `false`): a press within 56 CSS px of the tool picks it up, and dragging moves the arm after it (IK, below). Rejects if WebGPU, the device or the scene fails. |
| `viewer.setColorway(id)` | One of the scene's `colorways`. |
| `viewer.setTool(id \| null)` | One of the scene's `tools`, or `null` for the bare flange. The tool's chunk is fetched the first time it is asked for; the arm is not refetched. |
| `viewer.loadScene(url): Promise<boolean>` | Swap the scene, keep the camera (and the colourway and tool, where the new scene has them). Never rejects: `false` plus a non-fatal `error` event if the scene could not be loaded, and the old one stays up. |
| `viewer.setStudio('dark' \| 'light' \| null)` | Switch the studio look, or `null` for the scene's own. |
| `viewer.setView(azimuthDeg, elevationDeg)` | Elevation is clamped to the scene's range. |
| `viewer.setJoint(name, degrees)` | Clamped to the joint's range in the manifest. `name` is the joint's full name (`J2_sho_pitch`) or its prefix (`J2`). |
| `viewer.play(name = 'showcase'): boolean` | Start a motion loop: the arm eases between poses (offsets from the baked pose, pulled back until the tool stays in frame) and holds each for about 3 s, long enough to settle sharp. `false` under `prefers-reduced-motion`. Pauses while the tool is held, for 3 s after it is let go, while the tab is hidden and while the canvas is offscreen. |
| `viewer.stop()` | Stop the loop where it is. `setJoint` stops it too: a pose the page sets wins. |
| `viewer.toolScreen(): [x, y] \| null` | The grab point in CSS px within the canvas, for placing a "drag me" hint. |
| `viewer.resize()` | Re-read the canvas's CSS size. A `ResizeObserver` already calls it; this is for the cases one misses. |
| `viewer.destroy()` | Stop, drop listeners and GPU resources. |
| `viewer.on('ready' \| 'settled' \| 'error' \| 'interact' \| 'grab' \| 'release', fn)` | `ready`: the first frame of the current scene is on the canvas (again after each `loadScene`; a listener added late still hears it). `settled`: the picture is done. `interact`: the first press on the canvas (once). `grab` / `release`: the tool was picked up / let go. Returns a function that removes the listener. |

Behaviour worth knowing:

- **Draft, settle, stop.** While the pointer is down or something changed, it
  traces 1 sample per pass at a reduced size picked to keep a pass near 26 ms.
  Once nothing has changed for 140 ms it accumulates 64 samples at a larger
  size (picked from the measured cost so the settle takes a few seconds at
  most, capped at 0.7 MP and stretched onto the canvas), emits `settled`, and schedules nothing more until
  the next change. A change made from outside (a tool, a colour) puts four
  samples into the first frame it shows; a stream of them (a joint on a
  slider) is treated like a drag. Nothing moves on its own unless `play()` is
  called, and `play()` refuses under `prefers-reduced-motion`.
- **Grabbing** solves damped least squares over every actuated joint but the
  tool roll, toward the point under the finger in the plane facing the camera,
  keeping the tool's axis where it was when grabbed and drawing each joint
  softly toward the baked pose so the arm stays natural. It is clamped to the
  joint ranges and kept above the desk. A touch that starts on the tool does
  not scroll the page; one that starts elsewhere still does.
- **The studio look** is the shop's product-photo look, the same one
  `studio-stills` renders: the product on the page colour (`#0b0907` dark,
  `#f3eee4` light, exactly, at every pixel the product and its shadow leave
  alone), lit by a key, a top light, a muni-orange rim and a cool rim that
  turn with the camera, a dim room fill in the page colour, AgX, and a floor
  that is only its shadow, fading out round the base (which still bounces
  light back up, as Cycles' catcher does). Sharp CAD edges are shaded as if
  rounded to 0.6 mm and roughness wanders ±0.04, as in the Blender studio.
  The desk is hidden.
  The rig is sized from the product's rest bounds, so it holds still while
  the arm moves. Defined once in `crates/vcad-viewer-wasm/src/studio.rs`.
- **Then it refines.** The settle is only a bridge: 16 samples at a size
  that finishes in about 0.6 s, shown from its 5th pass. Then the picture
  is traced again at the largest size whose pass costs about 200 ms
  (priced from the settle's own timing; above the canvas's CSS resolution
  on an M-series Mac), shown from 8 samples (about 1.5 s after letting go)
  and on to 256. Any change drops straight back to drafting;
  `stats.refineSize` reports the size.
- **The tracer's budget.** On an M-series Mac a pixel-sample costs about
  110 ns whatever the path depth (1 to 6 bounces measured the same), so a
  960×800 frame of one sample is about 84 ms. Moving frames are therefore
  traced well under canvas resolution; that is the tracer's ceiling, not a
  setting.
- **Moving pictures are fresh.** While things keep moving (a drag, a grab,
  the motion loop) every frame shown is traced from scratch from 2 samples
  and denoised on its own: nothing is carried over from the frame before, so
  nothing trails. Its size is priced from the last settle's cost per
  pixel-sample, to keep a frame near 26 ms. (The renderer's motion blend,
  `setMotion`, is still there but the viewer no longer turns it on.)
- **Every frame is denoised.** Every frame shown goes through an edge-aware
  à-trous filter first (three 5×5 iterations),
  guided by the tracer's primary hits: taps never cross a change of part,
  floor or backdrop, a turned normal or a depth step. Its luminance
  tolerance shrinks as 1/√samples. Backdrop pixels pass through, so the
  page colour is exact. `denoise: false` (demo: `?nodenoise`) shows the
  bare average. From 12 samples a pixel on an edge keeps its own average,
  so settled edges stay anti-aliased; below that edges are mostly noise
  and are filtered within their own surface like the rest, then an
  anti-aliasing pass blends each edge pixel with its 3×3 once the frame is
  clean. Letting go keeps the moving frame's size, and the settle is shown
  from its 5th pass (100 ms after the last change), so stopping steps
  straight to sharper.
- **Settling drops sparkle.** A settling average drops sparkle as it lands: a sample brighter than 16 times its
  pixel's running mean is scaled down to that (kosm's outlier cap; on the
  stills this removes 70-90 % of the specks for mean ΔE under 0.1).
- **HDR** (`hdr`, above): the picture is the SDR one, in linear values,
  with what the tone curve pressed against white lifted into the display's
  headroom, only where the product covers the pixel; the page colour stays
  exact.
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

## Stills

`studio-stills` renders the shop's product images from the same scene, rig
and tone, natively (Metal/Vulkan via wgpu), so the stills and the live
viewer are one look:

```bash
cargo run --release -p vcad-viewer-wasm --features stills --bin studio-stills -- \
  <scene dir> <out dir> --tool knub --shots hero,front,side,top,detail \
  --themes dark,light --samples 256 --width 1800
```

Per shot and theme: `<shot>-<theme>.png` (16-bit, already over the page
colour) and `<shot>-<theme>.webp` (q88, through `cwebp`). Cameras follow the
shop's rules (angles from the base yaw, 36 mm sensor, 6:5, the product
filling 84 % of the limiting side; `detail` fits the tool end).
`--match viewer` uses the scene's viewer camera instead, for side-by-sides.
The mean is denoised, guided by albedo and normal: `--denoise auto` (the
default) uses Intel Open Image Denoise when a copy is installed (`$VCAD_OIDN`,
Homebrew's, or Blender's) and kosm's à-trous otherwise; `oidn`, `atrous` and
`off` choose. With OIDN, 16 samples are close to Blender's 128.

Look regression: `--check <dir>` compares each still with the approved one
of the same name in `<dir>` (the PNGs an approved run wrote) and exits 1 if
the look moved: both box-filtered to a 48-cell grid, compared in CIELAB,
failing past a mean ΔE of 0.6 or a 99th-percentile cell of 2.5 (`--max-de
0.6,2.5`). Run it at 64 spp with `--denoise off`, so it does not depend on
which denoiser a machine has. Measured on one Mac, it passes an unchanged
look (p99 ≤ 2.11) and fails every shot with all lights ×0.9 (p99 ≥ 2.60);
the margin is thin, so on another GPU check an unchanged render first.
Approved stills must be RGB over the page (as `studio-stills` writes them),
not transparent:

```bash
cargo run --release -p vcad-viewer-wasm --features stills --bin studio-stills -- \
  <scene dir> /tmp/look --tool knub --shots hero,side,detail \
  --samples 64 --width 600 --denoise off --check <approved dir>
```

It needs a GPU, so CI does not run it (hosted runners have none); run it
before merging a change to the tracer, the rig or the tone.

## Demo

```bash
node packages/viewer/scripts/build.mjs
uv run ... python packages/viewer/bake/bake_lymb.py packages/viewer/scenes/lymb
node packages/viewer/scripts/serve.mjs       # http://localhost:4178/demo/
```

Demo flags: `?play` runs the motion loop, `?nograb` turns grabbing off,
`?sdr` keeps an 8-bit canvas on an HDR display,
`?sweep` swings three joints forever (to judge a moving picture).

`scenes/` is not checked in. WebGPU needs a secure context: `localhost` is
one, a LAN address is not, so a phone needs HTTPS in front of the server.
