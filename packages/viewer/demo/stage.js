// What the stage demos share: a viewer on #stage in the studio look, a scroll stand-in (a range input that drives
// the chapter's setters, as the shop's scroll does), chapter buttons, part labels and a log.
// Flags: ?noraster (trace everything), ?trace (the tracer takes over at rest), ?light (the light studio), ?nolabels.

import { supported, createViewer } from '../dist/viewer.js';

const q = new URLSearchParams(location.search);
export const flags = { noraster: q.has('noraster'), trace: q.has('trace'), light: q.has('light'), labels: !q.has('nolabels') };

const log = document.getElementById('log');
export const say = (s) => {
  if (log) log.textContent = `${s}\n${log.textContent}`.slice(0, 3000);
};

/** createViewer with the demos' defaults; window.viewer for the console. */
export async function stage(scene, opts = {}) {
  if (!(await supported())) {
    say('WebGPU is not available here');
    throw new Error('no WebGPU');
  }
  document.body.classList.toggle('light', flags.light);
  const viewer = await createViewer(document.getElementById('stage'), {
    scene,
    studio: flags.light ? 'light' : 'dark',
    fit: 'product',
    raster: !flags.noraster,
    trace: flags.trace,
    ...opts,
  });
  viewer.on('error', (e) => say(`error: ${e.message}`));
  window.viewer = viewer;
  return viewer;
}

/**
 * Chapters: `[{ name, enter?(viewer), at?(viewer, k) }]`. `enter` runs once when the chapter is picked (a button,
 * or the scrubber crossing into it); `at(k)` runs on every scrubber move with k 0..1 through the chapter, the way
 * the shop's scroll drives setters.
 */
export function chapters(viewer, list) {
  const bar = document.getElementById('chapters');
  const scrub = document.getElementById('scrub');
  let cur = -1;
  let lastK = 0;
  let ready = true; // false while the chapter's enter() is still loading what it needs
  const go = (i, k = 0) => {
    lastK = k;
    if (i !== cur) {
      cur = i;
      say(`chapter ${i + 1}: ${list[i].name}`);
      bar.querySelectorAll('button').forEach((b, j) => b.classList.toggle('on', j === i));
      ready = false;
      // The scroll keeps moving while a chapter loads: its at() runs once enter() is done, at the latest k.
      Promise.resolve(list[i].enter?.(viewer)).finally(() => {
        if (cur !== i) return;
        ready = true;
        list[i].at?.(viewer, lastK);
      });
    }
    if (ready) list[i].at?.(viewer, k);
  };
  list.forEach((c, i) => {
    const b = document.createElement('button');
    b.textContent = `${i + 1}. ${c.name}`;
    b.onclick = () => {
      scrub.value = String(i / list.length + 0.0001);
      go(i, 0);
    };
    bar.append(b);
  });
  scrub.oninput = () => {
    const v = Number(scrub.value) * list.length;
    const i = Math.min(list.length - 1, Math.floor(v));
    go(i, v - i);
  };
  go(0, 0);
  return { go };
}

/** Labels over the canvas for `parts` ([{ name, arm? , text? }]), following the picture. */
export function labels(viewer, parts) {
  const box = document.getElementById('labels');
  if (!box || !flags.labels) return () => {};
  let list = parts;
  const draw = () => {
    box.replaceChildren();
    for (const p of list) {
      const s = viewer.partScreen(p.name, p.arm ? { arm: p.arm } : undefined);
      if (!s) continue;
      const el = document.createElement('span');
      el.textContent = p.text ?? p.name;
      el.style.left = `${s[0]}px`;
      el.style.top = `${s[1]}px`;
      box.append(el);
    }
    requestAnimationFrame(draw);
  };
  requestAnimationFrame(draw);
  return (next) => (list = next ?? []);
}
