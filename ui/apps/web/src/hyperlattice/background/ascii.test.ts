import { describe, expect, it } from "vite-plus/test";

import { pictureRect, createShapes, parseArt, pictureToCells } from "./ascii";
import { createGrid, levelOf } from "./grid";

// Empty, full, left half, top half: how much of each quarter they fill.
const [EMPTY, FULL, LEFT, TOP] = [0, 1, 2, 3];
const shapes = createShapes(new Float32Array([0, 0, 0, 0, 1, 1, 1, 1, 1, 0, 1, 0, 1, 1, 0, 0]));

/** One character per pixel: `#` is white, `.` is black and a space is see-through. */
const pixels = (...rows: ReadonlyArray<string>) =>
  new Uint8ClampedArray(
    [...rows.join("")].flatMap((c) => {
      const light = c === "#" ? 255 : 0;
      return [light, light, light, c === " " ? 0 : 255];
    }),
  );
const characterOf = (value: number) => (value === 0 ? EMPTY : (value - 1) / 24) | 0;
const draw = (dark: boolean, ...rows: ReadonlyArray<string>) => {
  const grid = createGrid(rows[0]!.length / 2, rows.length / 2, 2);
  pictureToCells(pixels(...rows), grid, shapes, { dark });
  return grid;
};

describe("pictureToCells", () => {
  it("picks the character with the shape of each cell", () => {
    const grid = draw(true, "..###.##", "..###...");
    expect([...grid.cells].map(characterOf)).toEqual([EMPTY, FULL, LEFT, TOP]);
  });

  it("draws the dark parts on a light theme", () => {
    const grid = draw(false, "..##", "..##");
    expect([...grid.cells].map(characterOf)).toEqual([FULL, EMPTY]);
  });

  it("leaves see-through parts empty on both", () => {
    for (const dark of [true, false]) {
      expect(draw(dark, "  #.", "  #.").cells[0]).toBe(0);
    }
  });

  it("uses the whole range of light of a pale picture", () => {
    const grid = createGrid(2, 1, 2);
    const pale = new Uint8ClampedArray(
      [100, 100, 160, 160, 100, 100, 160, 160].flatMap((v) => [v, v, v, 255]),
    );
    expect(pictureToCells(pale, grid, shapes, { dark: true })).toEqual({ low: 100, high: 160 });
    expect([...grid.cells].map(characterOf)).toEqual([EMPTY, FULL]);
    expect(levelOf(grid.cells[1]!)).toBe(11);
  });

  it("follows a film's range slowly", () => {
    const before = { low: 0, high: 100 };
    const range = pictureToCells(pixels("..##", "..##"), createGrid(2, 1, 2), shapes, {
      dark: true,
      before,
    });
    expect(range.high).toBeCloseTo(115.5);
  });

  it("handles more than one row", () => {
    const grid = draw(true, "....", "....", "..##", "..##");
    expect([...grid.cells].map(characterOf)).toEqual([EMPTY, EMPTY, EMPTY, FULL]);
  });
});

describe("pictureRect", () => {
  it("centers the entire image with equal margins", () => {
    expect(pictureRect(200, 100, 50, 50, "contain")).toEqual({ x: 0, y: -50, width: 200, height: 200 });
    expect(pictureRect(100, 200, 50, 50, "contain")).toEqual({ x: -50, y: 0, width: 200, height: 200 });
  });
  it("cuts both sides evenly", () => {
    expect(pictureRect(200, 100, 50, 50, "cover")).toEqual({ x: 50, y: 0, width: 100, height: 100 });
    expect(pictureRect(100, 200, 50, 50, "cover")).toEqual({ x: 0, y: 50, width: 100, height: 100 });
  });
});

describe("parseArt", () => {
  it("removes empty edges, line ends of Windows and colors of a terminal", () => {
    const art = parseArt("\r\n  \u001b[31m/\\\u001b[0m  \r\n   \\/\r\n\r\n");
    expect(art.lines.map((line) => line.join(""))).toEqual(["/\\", " \\/"]);
    expect(art.cols).toBe(3);
    expect(art.characters).toEqual(["/", "\\"]);
  });

  it("has no size without any text", () => {
    expect(parseArt(" \n ")).toEqual({ lines: [], cols: 0, characters: [] });
  });
});
