import { cell, type Grid, LEVELS, TEXT } from "./grid";

/** What pictures are drawn with. The space has to come first: it is the empty cell. */
export const PICTURE_CHARACTERS =
  " .'`,:;-_~\"^=+*!|/\\()<>[]{}?iltfjrcvxzsoeaunLTJFYVXCUOZ0Qdbpqhkmw#%&8B@MW$";

/** Each cell of a picture is compared by its four quarters, with this many steps of light. */
const STEPS = 10;

/**
 * Finds the character with the shape that is closest to each combination of four quarters.
 * `coverage` has four numbers for each character: how much of each quarter its ink fills.
 */
export function createShapes(coverage: Float32Array): Uint16Array {
  const most = Math.max(...coverage) || 1;
  const count = coverage.length / 4;
  const shapes = new Uint16Array(STEPS ** 4);
  for (let key = 0; key < shapes.length; key++) {
    const wanted = [
      Math.floor(key / STEPS ** 3),
      Math.floor(key / STEPS ** 2) % STEPS,
      Math.floor(key / STEPS) % STEPS,
      key % STEPS,
    ];
    let best = Number.POSITIVE_INFINITY;
    for (let index = 0; index < count; index++) {
      let distance = 0;
      let sum = 0;
      for (let quarter = 0; quarter < 4; quarter++) {
        const off = wanted[quarter]! / (STEPS - 1) - coverage[index * 4 + quarter]! / most;
        distance += off * off;
        sum += off;
      }
      // The light of the whole cell matters more than its shape.
      distance += (sum * sum) / 2;
      if (distance < best) {
        best = distance;
        shapes[key] = index;
      }
    }
  }
  return shapes;
}

/** The darkest and brightest light in the picture, without the few pixels beyond them. */
export interface Range {
  readonly low: number;
  readonly high: number;
}

function rangeOf(light: Uint8Array): Range {
  const counts = new Uint32Array(256);
  for (const value of light) counts[value]!++;
  const skip = light.length * 0.02;
  let low = 0;
  let high = 255;
  for (let seen = counts[0]!; seen <= skip && low < 255;) seen += counts[++low]!;
  for (let seen = counts[255]!; seen <= skip && high > 0;) seen += counts[--high]!;
  return high - low < 24 ? { low: 0, high: 255 } : { low, high };
}

/**
 * Turns pixels into characters. There are two pixels for each cell's width and two for its
 * height. On a light theme the ink is dark, so the dark parts of the picture get the most.
 */
export function pictureToCells(
  pixels: Uint8ClampedArray,
  grid: Grid,
  shapes: Uint16Array,
  { dark, before }: { readonly dark: boolean; readonly before?: Range | undefined },
): Range {
  const width = grid.cols * 2;
  const light = new Uint8Array(width * grid.rows * 2);
  for (let at = 0; at < light.length; at++) {
    const from = at * 4;
    const value = pixels[from]! * 0.299 + pixels[from + 1]! * 0.587 + pixels[from + 2]! * 0.114;
    // See-through parts stay empty on both kinds of theme.
    light[at] = ((dark ? value : 255 - value) * pixels[from + 3]!) / 255;
  }
  const now = rangeOf(light);
  // A film's range follows slowly, or it would flicker.
  const range = before
    ? { low: before.low * 0.9 + now.low * 0.1, high: before.high * 0.9 + now.high * 0.1 }
    : now;
  const step = (STEPS - 1) / (range.high - range.low);
  const quarter = (at: number) =>
    Math.min(STEPS - 1, Math.max(0, Math.round((light[at]! - range.low) * step)));
  for (let y = 0; y < grid.rows; y++) {
    for (let x = 0; x < grid.cols; x++) {
      const at = y * 2 * width + x * 2;
      const a = quarter(at);
      const b = quarter(at + 1);
      const c = quarter(at + width);
      const d = quarter(at + width + 1);
      const shape = shapes[((a * STEPS + b) * STEPS + c) * STEPS + d]!;
      const bright = (a + b + c + d) / (4 * (STEPS - 1));
      grid.cells[y * grid.cols + x] =
        shape === 0
          ? 0
          : cell(shape, Math.min(LEVELS - 1, Math.floor((0.35 + 0.65 * bright) * LEVELS)), TEXT);
    }
  }
  return range;
}

/** Canvas clips an oversized source rectangle proportionally, leaving transparent margins. */
export function pictureRect(
  width: number, height: number, boxWidth: number, boxHeight: number, fit: "cover" | "contain",
) {
  const scale = (fit === "contain" ? Math.min : Math.max)(boxWidth / width, boxHeight / height);
  const w = boxWidth / scale;
  const h = boxHeight / scale;
  return { x: (width - w) / 2, y: (height - h) / 2, width: w, height: h };
}

const MAX_LINES = 400;
const MAX_COLUMNS = 600;

export interface Art {
  readonly lines: ReadonlyArray<ReadonlyArray<string>>;
  readonly cols: number;
  /** Every character in it once, without the space. */
  readonly characters: ReadonlyArray<string>;
}

/** Reads pasted ASCII art: no empty edges, no tabs, no colors from a terminal. */
export function parseArt(text: string): Art {
  const clean = text
    // oxlint-disable-next-line no-control-regex -- terminal color codes start with escape
    .replace(/\u001b\[[0-9;?]*[A-Za-z]/g, "")
    .replace(/\r\n?/g, "\n")
    .replace(/\t/g, "    ")
    // oxlint-disable-next-line no-control-regex -- characters without a shape
    .replace(/[\u0000-\u0009\u000b-\u001f\u007f]/g, "");
  let lines = clean.split("\n").map((row) => row.trimEnd());
  while (lines.length > 0 && lines[0] === "") lines.shift();
  while (lines.at(-1) === "") lines.pop();
  const indents = lines
    .filter((row) => row !== "")
    .map((row) => row.length - row.trimStart().length);
  const indent = Math.min(...indents);
  lines = lines.slice(0, MAX_LINES).map((row) => row.slice(indent));
  const split = lines.map((row) => Array.from(row).slice(0, MAX_COLUMNS));
  const characters = new Set(split.flat());
  characters.delete(" ");
  return {
    lines: split,
    cols: split.reduce((most, row) => Math.max(most, row.length), 0),
    characters: [...characters],
  };
}
