import { code, codes, type Grid, PRIMARY, put, TEXT, type Tone } from "./grid";
import type { SceneName } from "./options";

/**
 * Draws one moment. Nothing is kept between frames: the same second always looks the same, so
 * a scene can stop, change its size or show a single still frame.
 */
export type Scene = (seconds: number, grid: Grid) => void;

/** A number from 0 to 1 that only depends on `seed`. */
function random(seed: number): number {
  let n = Math.imul(seed ^ 0x9e3779b9, 0x85ebca6b);
  n = Math.imul(n ^ (n >>> 13), 0xc2b2ae35);
  return ((n ^ (n >>> 16)) >>> 0) / 4_294_967_296;
}
const fade = (value: number) => value * value * (3 - 2 * value);
const clamp = (value: number) => Math.min(1, Math.max(0, value));

/** Smooth hills along the line at `y`, from 0 to 1. Ask from left to right: it keeps the last hill. */
function hills(y: number, seed: number): (x: number) => number {
  const top = Math.floor(y);
  const v = fade(y - top);
  const at = (i: number, j: number) => random(i * 374_761 + j * 668_265 + seed * 69_069);
  const height = (i: number) => at(i, top) * (1 - v) + at(i, top + 1) * v;
  let left = Number.NaN;
  let from = 0;
  let to = 0;
  return (x) => {
    const now = Math.floor(x);
    if (now !== left) {
      left = now;
      from = height(left);
      to = height(left + 1);
    }
    const u = fade(x - left);
    return from * (1 - u) + to * u;
  };
}

const FLAT = codes("\u00af-_");
const BAR = code("|");
const SLASH = code("/");
const BACKSLASH = code("\\");

/** The flat line that is highest, in the middle or lowest in its cell. */
const flatAt = (y: number) => FLAT[Math.min(2, Math.floor((y - Math.floor(y)) * 3))]!;

/** A line of the characters that slope like it. The light runs from one end to the other. */
function line(
  grid: Grid,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  light0: number,
  light1: number,
  tone: Tone,
) {
  const dx = x1 - x0;
  const dy = y1 - y0;
  // Cells are taller than wide, so what looks diagonal goes down less than one row a column.
  const flat = Math.abs(dy) < Math.abs(dx) * 0.6;
  const from = flat ? x0 : y0;
  const length = flat ? dx : dy;
  if (length === 0) return;
  const slope = (flat ? dy : dx) / length;
  const limit = flat ? grid.cols : grid.rows;
  const first = Math.max(0, Math.ceil(Math.min(from, from + length) - 0.5));
  const last = Math.min(limit - 1, Math.floor(Math.max(from, from + length) - 0.5));
  const diagonal = dx * dy > 0 ? BACKSLASH : SLASH;
  for (let step = first; step <= last; step++) {
    const along = step + 0.5 - from;
    const across = (flat ? y0 : x0) + along * slope;
    const light = light0 + (light1 - light0) * (along / length);
    if (flat) {
      const leans =
        Math.abs(slope) > 0.22 && Math.floor(across - slope / 2) !== Math.floor(across + slope / 2);
      put(grid, step, across, leans ? diagonal : flatAt(across), light, tone);
    } else {
      put(grid, across, step, Math.abs(slope) > 0.4 ? diagonal : BAR, light, tone);
    }
  }
}

const NODES = codes(".oO@");

/** A lattice of points and links that turns in space. */
const lattice: Scene = (seconds, grid) => {
  const { cols, rows, aspect } = grid;
  const turn = 0.5 + seconds * 0.08;
  const lean = 0.5 + 0.2 * Math.sin(seconds * 0.06);
  const [sin, cos] = [Math.sin(turn), Math.cos(turn)];
  const [sinLean, cosLean] = [Math.sin(lean), Math.cos(lean)];
  // Large enough that its corners leave the window as it turns.
  const zoom = Math.max(cols * 0.95, rows * aspect * 1.6);
  const light = (z: number) => clamp(1.25 - (z - 2.1) / 4.4) ** 1.5;
  const points: { x: number; y: number; z: number }[] = [];
  for (let i = -1; i <= 1; i++) {
    for (let j = -1; j <= 1; j++) {
      for (let k = -1; k <= 1; k++) {
        const depth = i * sin + k * cos;
        const z = j * sinLean + depth * cosLean + 3.7;
        points.push({
          x: cols / 2 + ((i * cos - k * sin) * zoom) / z,
          y: rows / 2 + ((j * cosLean - depth * sinLean) * zoom) / z / aspect,
          z,
        });
      }
    }
  }
  const link = (a: number, b: number) => {
    const from = points[a]!;
    const to = points[b]!;
    line(grid, from.x, from.y, to.x, to.y, light(from.z) * 0.62, light(to.z) * 0.62, TEXT);
    // A spark runs along the link now and then.
    const passed = (seconds * 0.16 + random(a * 27 + b)) % 1;
    if (random(a * 31 + b * 17 + Math.floor(seconds * 0.16 + random(a * 27 + b))) > 0.4) return;
    const at = passed;
    const x = from.x + (to.x - from.x) * at;
    const y = from.y + (to.y - from.y) * at;
    put(
      grid,
      x,
      y,
      code("*"),
      light(from.z + (to.z - from.z) * at) * Math.sin(at * Math.PI),
      PRIMARY,
    );
  };
  for (let at = 0; at < points.length; at++) {
    if (at % 3 < 2) link(at, at + 1);
    if (Math.floor(at / 3) % 3 < 2) link(at, at + 3);
    if (at < 18) link(at, at + 9);
  }
  for (const { x, y, z } of points) {
    const bright = light(z);
    const node = NODES[Math.min(NODES.length - 1, Math.floor(bright * NODES.length))]!;
    put(grid, x, y, node, clamp(bright + 0.25), PRIMARY);
    if (bright < 0.5) continue;
    put(grid, x - 1, y, code("("), bright, PRIMARY);
    put(grid, x + 1, y, code(")"), bright, PRIMARY);
  }
};

const STAR_FILL = codes(".:+*#%@");

/** Our logo's star: four points, with its sides bent inwards. `reach` is its height in rows. */
function star(grid: Grid, x: number, y: number, reach: number, light: number, tone: Tone) {
  const wide = reach * 0.66 * grid.aspect;
  // In the middle of a cell, so that both of its sides are the same.
  const [middle, center] = [Math.floor(x), Math.floor(y)];
  for (let row = Math.ceil(-reach); row <= reach; row++) {
    for (let column = Math.ceil(-wide); column <= wide; column++) {
      const u = Math.abs(column) / wide;
      const v = Math.abs(row) / reach;
      // Two of its sides meet a third of the way out.
      const inside = 1 - Math.min(u + v * 2.15, v + u * 2.15);
      if (inside <= 0) continue;
      const fill = Math.min(STAR_FILL.length - 1, Math.floor(inside * 1.3 * STAR_FILL.length));
      put(
        grid,
        middle + column,
        center + row,
        STAR_FILL[fill]!,
        light * (0.5 + 0.5 * Math.sqrt(inside)),
        tone,
      );
    }
  }
}

/** Small stars that drift, more of them along a band across the sky. */
function sky(seconds: number, grid: Grid, bottom: number, strength: number) {
  const { cols, rows } = grid;
  const count = Math.round((cols * bottom) / 26);
  const width = cols + 8;
  for (let n = 0; n < count; n++) {
    const depth = random(n * 7 + 1);
    const x = (random(n * 7 + 2) * width + seconds * (0.1 + depth * 0.4)) % width;
    const y = random(n * 7 + 3) * bottom;
    const band = Math.abs(y / rows - 0.85 + (x / width) * 0.7);
    if (random(n * 7 + 4) > 0.24 + 0.9 * Math.exp(-band * band * 22)) continue;
    const twinkle = 0.75 + 0.25 * Math.sin(seconds * (0.5 + depth) + n * 2.4);
    // Dark while it moves on to the next cell, which looks like twinkling instead of a jump.
    const between = 1 - Math.abs((x % 1) * 2 - 1) ** 5;
    const glyph = depth > 0.95 ? "*" : depth > 0.84 ? "+" : depth > 0.4 ? "." : "'";
    put(
      grid,
      Math.floor(x) - 4,
      y,
      code(glyph),
      (0.24 + 0.6 * depth * depth) * twinkle * between * strength,
      random(n * 7 + 5) > 0.84 ? PRIMARY : TEXT,
    );
  }
}

/** A night sky, with our two stars in it. */
const stars: Scene = (seconds, grid) => {
  const { cols, rows, aspect } = grid;
  sky(seconds, grid, rows, 1);
  const big = Math.max(3.2, rows * 0.15);
  // Beside the messages, below the details of a thread.
  const x = cols * 0.885;
  const y = rows * 0.58;
  const breathe = (offset: number) => 0.85 + 0.15 * Math.sin(seconds * 0.45 + offset);
  const aside = big * 0.33 * aspect;
  star(grid, x + aside, y - big / 2, big, breathe(0), PRIMARY);
  star(grid, x - aside, y + big / 2, big, breathe(1.6), PRIMARY);
  for (let n = 0; n < 6; n++) {
    const size = (0.3 + 0.3 * random(n * 11 + 5)) * big;
    const width = cols + 30;
    const shine = Math.max(0, Math.sin(seconds * 0.4 + n * 1.9)) ** 2;
    star(
      grid,
      ((random(n * 11 + 1) * width + seconds * 0.3) % width) - 15,
      ((n + 0.25 + 0.5 * random(n * 11 + 2)) / 6) * rows,
      Math.max(2.6, size * (0.8 + shine * 0.4)),
      0.4 + shine * 0.5,
      TEXT,
    );
  }
  // A shooting star every 13 seconds.
  const turn = Math.floor(seconds / 13);
  const moment = (seconds / 13 - turn) * 13;
  if (moment < 1.3) {
    const head = moment * 1.1;
    const x = cols * (0.1 + 0.5 * random(turn * 3 + 1)) + head * cols * 0.3;
    const y = rows * (0.08 + 0.3 * random(turn * 3 + 2)) + head * rows * 0.26;
    const long = Math.min(1, moment * 3) * cols * 0.13;
    const out = Math.min(1, (1.3 - moment) * 3);
    line(grid, x - long, y - (long * 0.26 * rows) / (cols * 0.3), x, y, 0, out, TEXT);
    put(grid, x, y, code("*"), out, PRIMARY);
  }
};

/** Ridges that roll towards you. Near ones hide the ones behind them. */
const waves: Scene = (seconds, grid) => {
  const { cols, rows } = grid;
  const horizon = rows * 0.24;
  sky(seconds * 0.3, grid, horizon + rows * 0.08, 0.7);
  const count = 17;
  const roll = seconds * 0.14;
  const heights = new Float32Array(cols + 1);
  // The highest place drawn so far in each column.
  const skyline = new Float32Array(cols).fill(rows + 1);
  for (let n = 0; n < count; n++) {
    // From the front to the back.
    const place = (n + (roll % 1)) / count;
    const distance = place * place * 5 + 1;
    const base = horizon + (rows * 1.1 - horizon) / distance ** 1.15;
    const row = n - Math.floor(roll);
    const tall = (rows * 0.34) / distance;
    const spread = (distance * 6.5) / cols;
    const large = hills(row * 0.33, 3);
    const small = hills(row * 0.5, 8);
    for (let x = 0; x <= cols; x++) {
      const across = (x - cols / 2) * spread;
      const hill = large(across * 0.6 + 40) * 0.75 + small(across * 1.7) * 0.25;
      heights[x] = base - fade(clamp(hill * 1.5 - 0.35)) * 1.25 * tall;
    }
    const near = clamp(1.25 - place) * clamp(place * count * 0.5 + 0.2);
    const tone = row % 4 === 0 ? PRIMARY : TEXT;
    for (let x = 0; x < cols; x++) {
      const slope = heights[x + 1]! - heights[x]!;
      const y = (heights[x + 1]! + heights[x]!) / 2;
      if (y >= skyline[x]!) continue;
      const crest = clamp((base - y) / Math.max(1, tall * 0.8));
      const glyph = Math.abs(slope) > 0.3 ? (slope > 0 ? BACKSLASH : SLASH) : flatAt(y);
      const light = near * (0.22 + 0.72 * crest);
      put(grid, x, y, glyph, light, tone);
      // A steep side has no gaps.
      const end = Math.min(skyline[x]!, y + Math.abs(slope) / 2);
      for (let under = Math.floor(y) + 1; under < end; under++) {
        put(grid, x, under, glyph, light, tone);
      }
      skyline[x] = y;
    }
  }
};

/** A map of hills that slowly change shape. */
const contours: Scene = (seconds, grid) => {
  const { cols, rows, aspect } = grid;
  const scale = 7.2 / Math.max(rows * aspect, cols * 0.62);
  const t = seconds * 0.05;
  const steps = 1.55;
  // The height is the sum of three waves. Each one's angle is a part for the column plus a part for
  // the row, and sin(a + b) = sin a cos b + cos a sin b, so no cell needs a sine of its own.
  const across = new Float64Array((cols + 1) * 6);
  for (let x = 0; x <= cols; x++) {
    const u = x * scale;
    const bend = Math.sin(u * 0.41 - t) * 0.6;
    const [a, b, c] = [u * 0.9 + bend + t, -bend * 0.8 - t * 0.7, u * 0.605 + bend * 0.5 + t * 0.9];
    across.set(
      [Math.sin(a), Math.cos(a), Math.sin(b), Math.cos(b), Math.sin(c), Math.cos(c)],
      x * 6,
    );
  }
  const fill = (heights: Float32Array, y: number) => {
    const v = y * aspect * scale;
    const bend = Math.sin(v * 0.62 + t * 1.3) * 0.9;
    const [b, c] = [v * 1.15 - bend * 0.8, v * 0.825 + bend * 0.5];
    const [sinA, cosA] = [Math.sin(bend), Math.cos(bend)];
    const [sinB, cosB] = [Math.sin(b), Math.cos(b)];
    const [sinC, cosC] = [Math.sin(c), Math.cos(c)];
    for (let x = 0, at = 0; x <= cols; x++, at += 6) {
      heights[x] =
        (across[at]! * cosA +
          across[at + 1]! * sinA +
          across[at + 2]! * cosB +
          across[at + 3]! * sinB +
          (across[at + 4]! * cosC + across[at + 5]! * sinC) * 0.8) *
        steps;
    }
  };
  let above = new Float32Array(cols + 1);
  let below = new Float32Array(cols + 1);
  fill(below, 0);
  for (let y = 0; y < rows; y++) {
    [above, below] = [below, above];
    fill(below, y + 1);
    for (let x = 0; x < cols; x++) {
      const [a, b, c, d] = [above[x]!, above[x + 1]!, below[x]!, below[x + 1]!];
      const middle = (a + b + c + d) / 4;
      const nearest = Math.round(middle);
      const right = (b + d - a - c) / 2;
      const down = (c + d - a - b) / 2;
      const flat = Math.abs(down) >= Math.abs(right);
      // Where the line runs through this cell, counted from its middle.
      const off = (nearest - middle) / (flat ? down : right);
      if (!(Math.abs(off) <= 0.5)) continue;
      const slope = flat ? -right / down : -down / right;
      const glyph = flat
        ? Math.abs(slope) > 0.3
          ? slope > 0
            ? BACKSLASH
            : SLASH
          : flatAt(y + 0.5 + Math.min(0.49, off))
        : Math.abs(slope) > 0.35
          ? slope > 0
            ? BACKSLASH
            : SLASH
          : BAR;
      const main = nearest % 3 === 0;
      const high = clamp((nearest / steps + 2.8) / 5.6);
      put(grid, x, y, glyph, main ? 0.55 + 0.4 * high : 0.18 + 0.4 * high, main ? PRIMARY : TEXT);
    }
  }
};

/** Half of a ring on the water, from its middle to its side, as the characters slope there. */
const RING_TOP = codes("\"'-.");
const RING_BOTTOM = codes("_.-'");

function ring(grid: Grid, x: number, y: number, wide: number, light: number, tone: Tone) {
  if (wide < 1.6) {
    put(grid, x, y, code(wide < 0.8 ? "." : "o"), light, tone);
    return;
  }
  const tall = wide > 7 ? 1 : 0;
  const reach = Math.floor(wide);
  for (let step = -reach; step <= reach; step++) {
    const part = Math.min(3, Math.floor((Math.abs(step) / (reach + 0.5)) ** 2 * 4.4));
    put(grid, x + step, y - tall, RING_TOP[part]!, light, tone);
    put(grid, x + step, y + 1, RING_BOTTOM[part]!, light, tone);
  }
  if (tall === 0) return;
  put(grid, x - reach - 1, y, code("("), light, tone);
  put(grid, x + reach + 1, y, code(")"), light, tone);
}

/** Rain on water. */
const rain: Scene = (seconds, grid) => {
  const { cols, rows } = grid;
  const shore = rows * 0.6;
  const lean = 0.2;
  // Light on the water, in short dashes that come and go. Longer towards the front.
  for (let n = 0; n < cols * 0.5; n++) {
    const front = random(n * 3 + 1);
    const long = 2 + Math.floor(front * 9 * random(n * 3 + 9));
    const shine = Math.max(0, Math.sin(seconds * 0.5 + n * 2.1)) * (0.14 + front * 0.2);
    const x = random(n * 3 + 2) * cols + Math.sin(seconds * 0.2 + n) * 2;
    for (let step = 0; step < long; step++) {
      put(
        grid,
        x + step,
        shore + front * (rows - shore),
        code(n % 3 === 0 ? "~" : "-"),
        shine,
        TEXT,
      );
    }
  }
  const drops = Math.round(cols * 1.15);
  for (let n = 0; n < drops; n++) {
    const depth = random(n * 5 + 1);
    const lands = shore + (rows - shore) * depth * 1.05;
    const speed = 16 + depth * 26;
    const fall = lands / speed;
    const cycle = fall + 1.6 + random(n * 5 + 2) * 2;
    const passed = seconds / cycle + random(n * 5 + 3);
    const round = Math.floor(passed);
    const moment = (passed - round) * cycle;
    const x = random(n * 5 + 4 + round * 7_919) * (cols + rows * lean);
    if (moment < fall) {
      const y = Math.floor(moment * speed);
      const long = 2 + Math.round(depth * 3);
      const glyph = depth > 0.45 ? SLASH : code("'");
      for (let part = 0; part < long; part++) {
        const light = (0.2 + depth * 0.7) * (1 - part / long);
        put(grid, x - (y - part) * lean, y - part, glyph, light, TEXT);
      }
      continue;
    }
    // The rings it leaves on the water, for the larger drops.
    const age = (moment - fall) / (1 + depth * 0.6);
    if (age > 1 || random(n * 5 + 6) > 0.6) continue;
    const light = (1 - age) ** 0.8 * (0.4 + depth * 0.6);
    const tone = random(n * 5 + 7) > 0.6 ? PRIMARY : TEXT;
    ring(grid, x - lands * lean, lands, 0.6 + age * (2.5 + depth * 9), light, tone);
  }
};

export const DRAW: Record<SceneName, Scene> = { lattice, stars, waves, contours, rain };
