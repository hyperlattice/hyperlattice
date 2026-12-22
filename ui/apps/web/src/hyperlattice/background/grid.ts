/**
 * The characters on screen, as one number for each cell: which character, how bright, and in
 * which of the theme's two colors. 0 is an empty cell.
 */
export interface Grid {
  readonly cols: number;
  readonly rows: number;
  /** How much taller than wide a cell is. */
  readonly aspect: number;
  readonly cells: Uint16Array;
}

export type Tone = 0 | 1;
export const TEXT: Tone = 0;
export const PRIMARY: Tone = 1;

/** Steps of brightness. More would look the same and make more cells change with each frame. */
export const LEVELS = 12;
/** What the scenes draw with. A line that is almost flat steps through the first three. */
export const CHARACTERS = "\u00af-_|/\\.'`,:;=+*~^\"()<>oO0xX#%&@$";
/** So that every character in every level and tone fits in 16 bits. */
export const MAX_CHARACTERS = 2_700;

const CODES = new Map(Array.from(CHARACTERS, (character, index) => [character, index]));

/** Where `character` is in `CHARACTERS`. */
export function code(character: string): number {
  const index = CODES.get(character);
  if (index === undefined) throw new Error(`No scene draws "${character}"`);
  return index;
}
export const codes = (characters: string): number[] => Array.from(characters, code);

export const cell = (index: number, level: number, tone: Tone) =>
  1 + level + LEVELS * (tone + 2 * index);
export const levelOf = (value: number) => (value - 1) % LEVELS;

export function createGrid(cols: number, rows: number, aspect: number): Grid {
  return { cols, rows, aspect, cells: new Uint16Array(cols * rows) };
}

/** Puts a character down, unless a brighter one is already there. */
export function put(grid: Grid, x: number, y: number, index: number, light: number, tone: Tone) {
  if (!(light > 0.02) || x < 0 || y < 0 || x >= grid.cols || y >= grid.rows) return;
  const level = Math.min(LEVELS - 1, (light * LEVELS) | 0);
  const at = (y | 0) * grid.cols + (x | 0);
  const before = grid.cells[at]!;
  if (before === 0 || levelOf(before) <= level) grid.cells[at] = cell(index, level, tone);
}
