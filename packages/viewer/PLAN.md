# Staging every shop page: plan

What the muni shop's remaining product pages need from `@vcad/viewer`, as features built in this order. Every call
is either a **setter the scroll can drive** (a value 0..1 or a pose, set every frame while scrolling, idempotent,
no motion of its own) or an **eased one-shot** (`ms`, returns a promise, a later call takes over). The shop's
`scrub()` interpolates chapter keys and calls setters each frame, so the setters come first. The wasm is unchanged
throughout (`cmp` against the last build); what would need wasm work is listed at the end.

## 0. One instance-state resolver (internal, first)

Visibility, opacity and offset each have several writers today (tools, swap, explode, slides, extras' `hide`). One
place computes each instance's state, main scene and extras alike:

- shown = not set dressing in the studio, the tool rule, not hidden by the page, opacity > 0;
- opacity = page opacity × reveal fades × swap fade;
- offset = place (main or extra) ∘ explode ∘ swap/seat ∘ slide.

Every bounds user (framing, studio rig, bench, labels) asks the same predicate, so "fits only what is visible"
falls out.

**Selectors**, used by every new call: an instance name (`fore`, or `fore#1`), a link name, a part name (scene
`parts`), `'@tool'` (the shown tool's instances), `'@arm'` (everything that is not a tool), `'*'` (all). Every call
takes `{ arm: id }` for an extra part (default the main scene).

## 1. Hide and ghost

```js
viewer.setHidden(['@arm'])                         // the tool alone; [] shows everything again
viewer.setHidden(['head'], { arm: 'rose' })        // an extra's, as addArm's `hide`
viewer.setOpacity('@arm', 0.25, { ms: 600 })       // ghost / fade in or out; 1 = solid
viewer.setOpacity('shell', 0.2, { arm: 'lymb' })   // the shell over a board inside it
```

Hidden instances are not drawn and not framed. Opacity is the raster tier's dithered coverage (MSAA, 4 levels,
Bayer-dithered); the tracer draws an instance from 0.5 up, so below that a ghost is a cutaway under `?noraster`.

## 2. Framing on what's visible, and a close-up

```js
viewer.setFocus('@tool')                          // the tool fills the stage
viewer.setFocus(['jaw_l', 'jaw_r'], { k: 0.6 })   // 60% of the way from the product fit to the jaws (scroll)
viewer.setFocus({ arm: 'skul' }, { ms: 900 })     // an extra part, eased in
viewer.setFocus({ box: [[x0, y0, z0], [x1, y1, z1]] })
viewer.setFocus({ mount: 'nerv', arm: 'lymb', r: 60 })
viewer.setFocus(null, { ms: 900 })                // back to the product fit
viewer.setView(30, 25, { ms: 900 })               // setView can ease too
viewer.spin(12)                                    // turntable, deg/s; spin(0) stops. Pauses as play() does
```

`setFocus` switches the fit to `'product'`. `k` blends the product fit and the focus fit (target and distance),
so a scroll can move between them; `ms` eases `k` to 1 (or to 0 with `null`). `margin` overrides `fitMargin`.

## 3. Tool reveal: the tool alone, then Lymb appears and it seats

```js
viewer.setToolSeat(1)                      // 0 seated .. 1 off the wrist: backed off its length, turned -45°
viewer.seatTool({ from: 1, to: 0, ms: 1400 })   // eased; resolves true when seated
```

Recipe (Gryp/Chuk/Knub chapter 1 → 2): `setHidden(['@arm'])`, `setToolSeat(1)`, `setFocus('@tool')` →
`setHidden([])`, `setOpacity('@arm', k)`, `setToolSeat(1 - k)`, `setFocus('@tool', { k: 1 - k })` with `k` from
the scroll. `swapTool` is unchanged.

## 4. Moving bodies (and the main scene)

```js
await viewer.placeBody('skul', { at: [600, 0, 740] }, { ms: 1600, lift: 220 })   // = placeArm, for a body
viewer.placeArm('skul', { at: [600, 0, 740] }, { from: { mount: 'neck', body: 'main' }, t: 0.4, lift: 220 }) // scroll
await viewer.placeBody('main', { mount: 'nerv', body: 'lymb' }, { ms: 1200 })  // the main scene moves too
viewer.addMounts('main', { hat: { origin: [0, 0, 12], rotation: I } })        // mounts without a re-bake
```

- `placeArm` / `placeBody` take `t`: the pose that fraction of the way from `from` (a place, default where it is)
  to `place`, along the same lifted arc, no motion of its own.
- `'main'` can be placed: its instances get the place through their offsets, as extras do. Pointer grabbing is off
  while the main scene stands anywhere but the origin.
- A part placed on a mount stays on it: when the body it's on moves, it follows (Nogn on Nerv inside Lymb).
- `addMounts(id, mounts)` adds or replaces mounts at run time (a board's spot in Lymb's base, without re-baking Lymb).

## 5. Exploded views and labels for any scene

```js
viewer.setExplode(t)                                   // as now, plus:
//  - a scene's own `explode: { "<instance | part>": [dx, dy, dz] }` (mm at t = 1, rest frame), else for a jointless
//    scene each instance pushed out from the centre;
//  - an extra's `explode: [dx, dy, dz]` (world mm at t = 1): addArm / addBody / placeArm option
viewer.getParts({ arm })           // the scene's `parts: [{ name, instances, model? }]` when it has them
viewer.partScreen('nogn', { arm: 'nogn' })   // any part, instance or link of any scene; partDepth too
```

## 6. Ghost / x-ray / section

Ghost is `setOpacity` (1). A section cut needs a clip plane in both tiers: wasm work, not in this PR. Bake-side
stand-in: bake the shell's near half as its own part (`bake_static.mjs --parts`) and hide it.

## 7. More than one chain

```js
viewer.setJoint('FL_hip', 20)               // full names always work; a short name only where it's unique
viewer.setPose({ FL_hip: 20, FL_knee: -40, FR_hip: -20 }, { ms: 700 })   // several joints at once, eased (or ms 0)
viewer.play('walk')                         // a scene's `motions: { walk: [{...}, ...] }`, or play([...poses])
```

- Short names: `J2` for `J2_sho_pitch` as before, but only when no other joint shares the prefix (`FL_hip` /
  `FL_knee` keep their full names). `getPose` keys by the same rule.
- A scene without a tool mount works everywhere (play, framing, explode, labels); grab and the tool calls say no.
- `scripts/bake_rig.mjs`: GLB + `rig.json` (links: name, parent, joint axis/origin/range, which GLB nodes ride on
  each) → an articulated scene, the bake Frog and Kywy need.

## 8. The configurator: several products in one picture

All of the above, composed: the arm (main) with its tool, the controller and brain as extras on mounts added with
`addMounts` inside the base, the base ghosted, the parts labelled. `loadScene` (another arm size) keeps extras and
re-resolves mount-placed ones on the new arm's mounts.

## Bakes each page needs

| page | bake |
|---|---|
| Gryp, Chuk, Knub | Lymb Pro/Mini/Max as now; Chuk needs its tool chunk and a rotary `slides` entry for the lock (see below). |
| Skul | Rose re-baked with `--parts` so her head is its own part (hideable); Skul as a static body with a `base` and Rose gets a `neck` mount. |
| Hart, Nerv, Nogn, Torc | each a static body from its GLB (`bake_static.mjs`, KiCad GLBs need `--units m --y-up`; decimate past ~150k triangles), with `parts` for labels and `explode` offsets; mounts for where each sits in Lymb / Rose / Frog (`addMounts` or the host's re-bake). |
| Frog (3 sizes), Kywy | `bake_rig.mjs` from the source repo's GLB + rig description. |
| Configurator | the above. |

## Needs wasm (not done)

- **Section cut**: a clip plane in raster and tracer.
- **A premium ghost**: an alpha-blended, Fresnel-rimmed pass. The dither ghost is legible but reads as a screen
  door at large sizes.
- **Rotary slides** (Chuk's lock) do NOT need wasm: instance offsets are full rigid motions. Built as a move
  flag: `slides[].moves[]: { instance, axis, origin, turn: true }`, a degree per unit.

## What was built (status)

Every item 0-8 above is in `src/index.js`, JS only; the wasm is byte-identical to the one before this work.
Demos (each scrubbed like the page's scroll, checked in raster and `?noraster`, shots in `demo/shots/`):

| demo | items |
|---|---|
| `demo/tool-reveal.html` | 1, 2, 3, 7 (`turn` slide) |
| `demo/skul.html` | 1, 2, 4 |
| `demo/boards.html` | 2, 4, 5, 6 |
| `demo/quad.html` | 5, 6, 7 |
| `demo/configurator.html` | 4, 6, 8 |

Also: the studio rig lit a palm-sized product blown white (its panels are sized in product diagonals at fixed
watts, so irradiance goes as 1/diagonal²); under 0.5 m (below every arm: Lymb Mini is 0.64 m bare) the exposure is now scaled back by (diag / 0.5 m)².
Differences from the sketches above: `setFocus` margins are `fitMargin` units (0.1 reads as a close-up, not 0.3);
the Skul desk is a stand-in body with a `top` mount, landing via `placeBody('main', { mount: 'top', body: 'desk' },
{ t, from: { mount: 'neck', body: 'rose' }, lift })`.
