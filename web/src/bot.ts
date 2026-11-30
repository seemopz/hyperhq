// Pixel avatars for agents: a robot built from parts picked by a seed (the AGENT.md `avatar` field,
// else the name), drawn on a 16-unit grid. At 32×32 each unit is 2×2 pixels plus shading, glints and
// scanlines. Pure: the same seed, role, state and time give the same pixels.

export type BotState = "idle" | "running" | "blocked" | "paused";

/// What an agent's avatar shows: a run beats a blocked task, which beats paused.
export function agentState(a: { paused: boolean; blocked?: boolean }, running: boolean): BotState {
  return running ? "running" : a.blocked ? "blocked" : a.paused ? "paused" : "idle";
}

/// Colour keys; `bot-colors` in Avatar turns them into the palette from `styles.css`.
export type Key =
  | "m" | "l" | "d" | "dd" | "b" | "bm" | "bdd" | "acc"
  | "scr" | "scr2" | "glint" | "sky" | "skyL" | "danger" | "ok" | "off"
  | "hat" | "hatL" | "hatD" | "tie" | "tieD" | "glass" | "blush" | "zz";

export const HUES = 8;

export interface Parts {
  head: number; face: number; eyes: number; mouth: number; ant: number;
  ears: number; chest: number; deco: number; hue: number; body: number; phase: number;
}

function fnv1a(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

/// mulberry32: a small seeded generator, so a seed always yields the same parts.
function rng(seed: number) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function parts(seed: string): Parts {
  const r = rng(fnv1a(seed));
  const i = (n: number) => Math.floor(r() * n);
  const hue = i(HUES);
  const body = r() < 0.45 ? i(HUES) : hue;
  return { head: i(6), face: i(3), eyes: i(6), mouth: i(5), ant: i(5), ears: i(3), chest: i(3), deco: i(4), hue, body, phase: r() * 3000 };
}

/// A person's colour (one of the bot hues), picked by their name.
export const personHue = (name: string) => fnv1a(name) % HUES;

/// A person's initial in their hue: darkest as fill, main as ring, light as letter; null without a
/// page to read the palette from (server-side rendering in tests).
export function personColours(name: string) {
  if (typeof getComputedStyle === "undefined") return null;
  const [m, l, , dd] = colours().hues[personHue(name)].map((c) => `rgb(${c.join(" ")})`);
  return { background: dd, borderColor: m, color: l };
}

/// A fresh seed for "reroll": short, printable, unlikely to repeat.
export function newSeed(): string {
  return Math.random().toString(36).slice(2, 10);
}

/// A moment with open eyes, no bob and no shake: the frame of bots that stand still.
const STILL = 1000;

/// The sprite at time `t` (ms) as N×N colour keys, row by row; null is transparent. `t = null` is the still frame.
export function botPixels(seed: string, role: string | null | undefined, state: BotState, n: 16 | 32, t: number | null): (Key | null)[] {
  const k = n / 16;
  const p = parts(seed);
  const tt = t === null ? STILL : t + p.phase;
  const g: (Key | null)[] = new Array(n * n).fill(null);
  const R = (x: number, y: number, w: number, h: number, key: Key | null) => {
    for (let j = Math.round(y * k); j < Math.round((y + h) * k); j++)
      for (let i = Math.round(x * k); i < Math.round((x + w) * k); i++) if (i >= 0 && j >= 0 && i < n && j < n) g[j * n + i] = key;
  };
  const P = (i: number, j: number, key: Key) => {
    if (i >= 0 && j >= 0 && i < n && j < n) g[j * n + i] = key;
  };
  const at = (i: number, j: number) => (i < 0 || j < 0 || i >= n || j >= n ? null : g[j * n + i]);
  const blink = (ms: number) => Math.floor(tt / ms) % 2 === 1;

  // Head
  const { L, T, W } = p.head === 2 ? { L: 2, T: 5, W: 12 } : { L: 3, T: 4, W: 10 };
  const B = 11, Rt = L + W - 1;
  R(L, T, W, B - T + 1, "m");
  if (p.head === 1) for (const [x, y] of [[L, T], [Rt, T], [L, B], [Rt, B]]) R(x, y, 1, 1, null);
  if (p.head === 3 || p.head === 4) { R(L, T, 2, 1, null); R(Rt - 1, T, 2, 1, null); R(L, T + 1, 1, 1, null); R(Rt, T + 1, 1, 1, null); }
  if (p.head === 4) { R(L, B, 2, 1, null); R(Rt - 1, B, 2, 1, null); R(L, B - 1, 1, 1, null); R(Rt, B - 1, 1, 1, null); }
  if (p.head === 5) { R(L - 1, T, W + 2, 2, "m"); R(L, B, 1, 1, null); R(Rt, B, 1, 1, null); }
  if (p.deco === 1) R(L + (p.head === 5 ? 0 : 1), T + 1, W - (p.head === 5 ? 0 : 2), 1, "acc");
  if (p.ears === 1) {
    R(L - 1, T + 3, 1, 2, "d"); R(Rt + 1, T + 3, 1, 2, "d");
    if (k > 1) { P((L - 1) * 2, (T + 3) * 2 + 1, "l"); P((Rt + 1) * 2 + 1, (T + 3) * 2 + 1, "l"); }
  }
  if (p.ears === 2) { R(L - 1, T + 2, 1, 4, "d"); R(Rt + 1, T + 2, 1, 4, "d"); R(L - 2, T + 3, 1, 2, "dd"); R(Rt + 2, T + 3, 1, 2, "dd"); }

  // Neck and body
  R(7, 12, 2, 1, "d"); R(3, 13, 10, 3, "b"); R(3, 13, 1, 1, null); R(12, 13, 1, 1, null);
  if (p.chest === 1) R(5, 14, 4, 1, "scr");
  if (p.chest === 2) R(4, 15, 8, 1, "bdd");

  // Face and eyes; sky only while running (sky means live in the UI).
  const lit = p.face !== 1;
  const eyeK: Key = state === "running" ? "sky" : state === "blocked" ? "danger" : lit ? "l" : "scr";
  const off = state === "running" ? [0, 1, 0, -1][Math.floor(tt / 260) % 4] : 0;
  if (p.face === 0) R(4, 6, 8, 4, "scr");
  if (p.face === 2) R(L + 1, 7, W - 2, 2, "scr");
  if (p.deco === 2 && p.face !== 0) { R(4, 9, 1, 1, "blush"); R(11, 9, 1, 1, "blush"); }
  if (p.deco === 3 && k > 1) { P(L * 2 + 2, (T + 1) * 2, "l"); P(L * 2 + 3, (T + 1) * 2, "l"); P(L * 2 + 2, (T + 1) * 2 + 1, "l"); }
  const E = (x: number, y: number, w: number, h: number) => {
    R(x, y, w, h, eyeK);
    if (k > 1 && state !== "blocked" && eyeK !== "scr") P(Math.round(x * k), Math.round(y * k), "glint");
  };
  let eyes = p.eyes;
  if (role === "reviewer" && (eyes === 2 || eyes === 3)) eyes = 1; // these would hide behind the glasses
  if (state === "paused") { R(5, 8, 2, 1, lit ? "off" : "d"); R(9, 8, 2, 1, lit ? "off" : "d"); }
  else if (state === "idle" && tt % 3400 < 150) { R(5, 8, 2, 1, eyeK); R(9, 8, 2, 1, eyeK); }
  else if (state === "blocked" && k > 1) {
    for (const [x, y] of [[5, 7], [9, 7]]) for (let d = 0; d < 4; d++) { P(x * 2 + d, y * 2 + d, "danger"); P(x * 2 + 3 - d, y * 2 + d, "danger"); }
  }
  else if (eyes === 0) { E(5 + off, 7, 1, 2); E(10 + off, 7, 1, 2); }
  else if (eyes === 1) { E(5 + off, 7, 2, 2); E(9 + off, 7, 2, 2); }
  else if (eyes === 2) {
    R(4, 7, 8, 1, lit ? "d" : "scr");
    const q = Math.floor(tt / 120) % 14;
    if (state === "running") E(4 + (q < 7 ? q : 13 - q), 7, 1, 1);
    else E(6.5, 7, 3, 1);
  }
  else if (eyes === 3) E(7 + off, 7, 2, 2);
  else if (eyes === 4) { E(6 + off, 8, 1, 1); E(9 + off, 8, 1, 1); }
  else for (const [x, y] of [[4, 8], [5, 7], [6, 8], [9, 8], [10, 7], [11, 8]]) R(x + off, y, 1, 1, eyeK);
  if (role === "reviewer") for (const x of [4, 8]) { R(x, 6, 4, 1, "glass"); R(x, 9, 4, 1, "glass"); R(x, 6, 1, 4, "glass"); R(x + 3, 6, 1, 4, "glass"); }

  // Mouth
  if (p.mouth === 0) R(6, 10, 4, 1, "d");
  if (p.mouth === 1) { R(5, 10, 1, 1, "d"); R(7, 10, 2, 1, "d"); R(10, 10, 1, 1, "d"); }
  if (p.mouth === 3) { R(5, 10, 6, 1, "scr"); if (k > 1) for (let x = 5; x < 11; x++) { P(x * 2, 20, "glint"); P(x * 2, 21, "l"); } }
  if (p.mouth === 4) R(7, 10, 2, 1, "scr");

  // Antenna, unless a crown or a helmet sits there
  const tip: Key = state === "running" ? (blink(240) ? "sky" : "skyL") : state === "blocked" ? "danger" : state === "paused" ? "off" : Math.sin(tt / 700) > 0 ? "l" : "m";
  if (role !== "manager" && role !== "worker") {
    if (p.ant === 0) { R(10, T - 2, 1, 2, "d"); R(10, T - 3, 1, 1, tip); }
    if (p.ant === 1) { R(5, T - 2, 1, 2, "d"); R(10, T - 2, 1, 2, "d"); R(5, T - 3, 1, 1, tip); R(10, T - 3, 1, 1, tip); }
    if (p.ant === 2) { R(7, T - 1, 2, 1, "d"); R(7, T - 2, 2, 1, tip); }
    if (p.ant === 3) { R(4, T - 3, 1, 3, "m"); R(11, T - 3, 1, 3, "m"); R(4, T - 2, 1, 1, "acc"); R(11, T - 2, 1, 1, "acc"); }
    if (p.ant === 4) {
      R(7, T - 1, 2, 1, "d");
      const spin = state === "running" ? blink(110) : state === "idle" ? blink(600) : false;
      const blade: Key = tip === "off" ? "d" : "l";
      if (spin) R(4, T - 2, 8, 1, blade); else R(6, T - 2, 4, 1, blade);
    }
  }

  // Role gear
  if (role === "manager") {
    R(5, T - 1, 6, 1, "hat"); R(5, T - 2, 1, 1, "hat"); R(7, T - 2, 2, 1, "hat"); R(10, T - 2, 1, 1, "hat");
    if (k > 1) { P(15, (T - 1) * 2, "danger"); P(16, (T - 1) * 2, "danger"); }
    R(7, 13, 2, 3, "tie");
    if (k > 1) R(7, 13, 2, 0.5, "tieD");
  }
  if (role === "worker") {
    R(p.head === 5 ? L - 2 : L - 1, T, p.head === 5 ? W + 4 : W + 2, 1, "hat");
    R(L + 1, T - 2, W - 2, 2, "hat");
    if (k > 1) R(7, T - 2, 2, 2, "hatL");
  }

  // Status light on the chest
  R(10, 14, 1, 1, state === "running" ? (blink(240) ? "sky" : "skyL") : state === "blocked" ? (blink(400) ? "danger" : "off") : state === "paused" ? "off" : Math.sin(tt / 900) > 0 ? "ok" : "off");

  // Shading: light where the top (and at 32, the left) edge meets nothing, dark at the bottom (right).
  const s = g.slice();
  const shade: Partial<Record<Key, [Key, Key]>> = { m: ["l", "d"], hat: ["hatL", "hatD"], b: ["bm", "bdd"] };
  for (let j = 0; j < n; j++) for (let i = 0; i < n; i++) {
    const v = g[j * n + i];
    const f = v && shade[v];
    if (!f) continue;
    if (at(i, j - 1) === null) s[j * n + i] = f[0];
    else if (at(i, j + 1) === null) s[j * n + i] = f[1];
    else if (k > 1 && at(i - 1, j) === null) s[j * n + i] = f[0];
    else if (k > 1 && at(i + 1, j) === null) s[j * n + i] = f[1];
  }
  if (k > 1) for (let j = 1; j < n; j += 2) for (let i = 0; i < n; i++) if (s[j * n + i] === "scr") s[j * n + i] = "scr2";

  // Motion: bob while running, shake now and then while blocked.
  const dy = state === "running" && Math.floor(tt / 380) % 2 ? -1 : 0;
  const dx = state === "blocked" && tt % 2200 < 420 ? (blink(70) ? 1 : -1) : 0;
  const out: (Key | null)[] = new Array(n * n).fill(null);
  for (let j = 0; j < n; j++) for (let i = 0; i < n; i++) {
    const v = s[j * n + i];
    const x = i + dx, y = j + dy;
    if (v && x >= 0 && y >= 0 && x < n && y < n) out[y * n + x] = v;
  }
  const O = (x: number, y: number, w: number, h: number, key: Key) => {
    for (let j = y * k; j < (y + h) * k; j++) for (let i = x * k; i < (x + w) * k; i++) out[j * n + i] = key;
  };
  if (state === "blocked" && blink(400)) { O(14, 0, 1, 2, "danger"); O(14, 3, 1, 1, "danger"); }
  if (state === "paused") { const z = Math.floor(tt / 500) % 4; O(13 + (z % 2), 3 - z, 1, 1, "zz"); }
  return out;
}

type Rgb = [number, number, number];
let palette: { hues: Rgb[][]; grey: Rgb[]; fixed: Partial<Record<Key, Rgb>> } | null = null;

/// The colours from `--bot-*` and the shared status colours in `styles.css`, read once.
function colours() {
  if (palette) return palette;
  const css = getComputedStyle(document.documentElement);
  const rgb = (hex: string): Rgb => {
    const h = hex.trim().replace("#", "");
    return [0, 2, 4].map((i) => parseInt(h.slice(i, i + 2), 16)) as Rgb;
  };
  const one = (name: string) => rgb(css.getPropertyValue(name));
  const ramp = (name: string) => css.getPropertyValue(name).trim().split(/\s+/).map(rgb);
  palette = {
    hues: Array.from({ length: HUES }, (_, i) => ramp(`--bot-${i}`)),
    grey: ramp("--bot-grey"),
    fixed: {
      scr: one("--bot-screen"), scr2: one("--bot-screen-2"), glint: one("--bot-glint"), sky: one("--sky"), skyL: one("--bot-sky-l"),
      danger: one("--danger"), ok: one("--ok"), off: one("--bot-off"), hat: one("--warn"), hatL: one("--bot-hat-l"),
      hatD: one("--bot-hat-d"), tie: one("--danger"), tieD: one("--bot-tie-d"), glass: one("--bot-glass"), blush: one("--bot-blush"),
    },
  };
  return palette;
}

/// Draws the sprite into a canvas of N×N pixels; a paused agent turns grey.
export function paint(canvas: HTMLCanvasElement, seed: string, role: string | null | undefined, state: BotState, t: number | null) {
  const n = canvas.width as 16 | 32;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const c = colours();
  const p = parts(seed);
  const head = state === "paused" ? c.grey : c.hues[p.hue];
  const body = state === "paused" ? c.grey : c.hues[p.body];
  const of: Partial<Record<Key, Rgb>> = {
    ...c.fixed, m: head[0], l: head[1], d: head[2], dd: head[3], b: body[2], bm: body[0], bdd: body[3], acc: body[0], zz: c.grey[1],
  };
  const img = ctx.createImageData(n, n);
  botPixels(seed, role, state, n, t).forEach((key, i) => {
    const v = key && of[key];
    if (!v) return;
    img.data.set([v[0], v[1], v[2], 255], i * 4);
  });
  ctx.putImageData(img, 0, 0);
}
