import { createGrid, type Grid, LEVELS } from "./grid";

const FONT =
  '"Cascadia Mono", "Cascadia Code", Consolas, "SF Mono", Menlo, "DejaVu Sans Mono", monospace';
/** Enough for 1920 × 1080 at a scale of 1.4. Larger windows get a coarser picture instead. */
const MAX_PIXELS = 4_200_000;
const MAX_SCALE = 2;
const LINE_HEIGHT = 1.2;

export interface Ink {
  readonly text: string;
  readonly primary: string;
}

/**
 * Draws a grid of characters. Each character is drawn once, in each brightness and color, and
 * copied from there. Only cells that changed since the last frame are drawn again.
 */
export class Glyphs {
  readonly canvas: HTMLCanvasElement;
  grid: Grid = createGrid(0, 0, 2);
  #context: CanvasRenderingContext2D;
  #atlas = document.createElement("canvas");
  #shown = new Uint16Array(0);
  #key = "";
  #cellWidth = 1;
  #cellHeight = 1;
  /** Something else has to be drawn on top of every cell, such as a picture's colors. */
  tint: CanvasImageSource | null = null;
  /**
   * Copy pixels instead of asking the canvas for each cell. Faster when thousands of cells change
   * in a frame, as in a moving picture, but it keeps the whole picture in memory.
   */
  byPixels = false;
  #pixels: { picture: ImageData; from: Uint32Array; to: Uint32Array } | null = null;

  /** `restored` is called when the graphics card forgot the canvas; it has to be set up again. */
  constructor(canvas: HTMLCanvasElement, restored: () => void) {
    const context = canvas.getContext("2d");
    if (!context) throw new Error("This browser has no canvas");
    this.canvas = canvas;
    this.#context = context;
    canvas.addEventListener("contextrestored", () => {
      this.#key = "";
      restored();
    });
  }

  /** `true` if the grid has a new size, so that it has to be filled again. */
  setup(
    width: number,
    height: number,
    size: number,
    characters: ReadonlyArray<string>,
    ink: Ink,
  ): boolean {
    const scale = Math.min(
      window.devicePixelRatio || 1,
      MAX_SCALE,
      Math.sqrt(MAX_PIXELS / Math.max(1, width * height)),
    );
    const font = `${size * scale}px ${FONT}`;
    const key = JSON.stringify([font, characters, ink]);
    const fresh = key !== this.#key;
    if (fresh) {
      this.#key = key;
      this.#draw(font, size * scale, characters, ink);
    }
    const [pixelsWide, pixelsHigh] = [Math.ceil(width * scale), Math.ceil(height * scale)];
    const cols = Math.ceil(pixelsWide / this.#cellWidth);
    const rows = Math.ceil(pixelsHigh / this.#cellHeight);
    const resized = this.canvas.width !== pixelsWide || this.canvas.height !== pixelsHigh;
    if (resized) {
      this.canvas.width = pixelsWide;
      this.canvas.height = pixelsHigh;
    } else if (fresh) {
      this.#context.clearRect(0, 0, pixelsWide, pixelsHigh);
    }
    if (cols !== this.grid.cols || rows !== this.grid.rows || fresh) {
      this.grid = createGrid(cols, rows, this.#cellHeight / this.#cellWidth);
      this.#shown = new Uint16Array(cols * rows);
      this.#pixels = null;
      return true;
    }
    if (resized) {
      this.#shown.fill(0);
      this.#pixels = null;
    }
    return resized;
  }

  #draw(font: string, size: number, characters: ReadonlyArray<string>, ink: Ink) {
    const atlas = this.#atlas;
    const context = atlas.getContext("2d")!;
    context.font = font;
    this.#cellWidth = Math.max(2, Math.round(context.measureText("0").width));
    this.#cellHeight = Math.max(3, Math.round(size * LINE_HEIGHT));
    atlas.width = this.#cellWidth * characters.length;
    atlas.height = this.#cellHeight * LEVELS * 2;
    context.font = font;
    context.textAlign = "center";
    context.textBaseline = "middle";
    for (const [tone, color] of [ink.text, ink.primary].entries()) {
      context.fillStyle = color;
      for (let level = 0; level < LEVELS; level++) {
        context.globalAlpha = (level + 1) / LEVELS;
        const y = (tone * LEVELS + level) * this.#cellHeight;
        characters.forEach((character, index) => {
          context.save();
          context.beginPath();
          context.rect(index * this.#cellWidth, y, this.#cellWidth, this.#cellHeight);
          context.clip();
          context.fillText(character, (index + 0.5) * this.#cellWidth, y + this.#cellHeight * 0.53);
          context.restore();
        });
      }
    }
  }

  /** How much of each quarter of its cell every character fills. */
  coverage(count: number): Float32Array {
    const [width, height] = [this.#cellWidth, this.#cellHeight];
    const copy = document.createElement("canvas");
    copy.width = width * count;
    copy.height = height;
    const context = copy.getContext("2d", { willReadFrequently: true })!;
    const top = (LEVELS - 1) * height;
    context.drawImage(this.#atlas, 0, top, copy.width, height, 0, 0, copy.width, height);
    const { data } = context.getImageData(0, 0, copy.width, height);
    const filled = new Float32Array(count * 4);
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < copy.width; x++) {
        const quarter = (y * 2 >= height ? 2 : 0) + ((x % width) * 2 >= width ? 1 : 0);
        filled[Math.floor(x / width) * 4 + quarter]! += data[(y * copy.width + x) * 4 + 3]!;
      }
    }
    return filled;
  }

  /** Draws the cells that changed and says how many there were. */
  paint(): number {
    const count = this.byPixels ? this.#copyCells() : this.#drawCells();
    if (this.tint) {
      const context = this.#context;
      context.globalCompositeOperation = "source-atop";
      context.imageSmoothingEnabled = true;
      const { cols, rows } = this.grid;
      context.drawImage(this.tint, 0, 0, cols * this.#cellWidth, rows * this.#cellHeight);
      context.globalCompositeOperation = "source-over";
    }
    return count;
  }

  #copyCells(): number {
    const { cols, rows, cells } = this.grid;
    const shown = this.#shown;
    const atlas = this.#atlas;
    const [width, height] = [this.#cellWidth, this.#cellHeight];
    if (this.#pixels === null) {
      const picture = new ImageData(cols * width, rows * height);
      const all = atlas.getContext("2d")!.getImageData(0, 0, atlas.width, atlas.height);
      this.#pixels = {
        picture,
        from: new Uint32Array(all.data.buffer),
        to: new Uint32Array(picture.data.buffer),
      };
    }
    const { picture, from, to } = this.#pixels;
    // Reading a canvas' width in the loop below would take longer than the copying.
    const wide = atlas.width;
    const line = cols * width;
    let count = 0;
    for (let at = 0; at < cells.length; at++) {
      const value = cells[at]!;
      if (value === shown[at]) continue;
      count++;
      shown[at] = value;
      const look = value - 1;
      let source = Math.floor(look / (LEVELS * 2)) * width + (look % (LEVELS * 2)) * height * wide;
      let target = (at % cols) * width + Math.floor(at / cols) * height * line;
      for (let y = 0; y < height; y++) {
        if (value === 0) to.fill(0, target, target + width);
        else for (let x = 0; x < width; x++) to[target + x] = from[source + x]!;
        source += wide;
        target += line;
      }
    }
    if (count > 0) this.#context.putImageData(picture, 0, 0);
    return count;
  }

  #drawCells(): number {
    const { cols, cells } = this.grid;
    const context = this.#context;
    const shown = this.#shown;
    const [width, height] = [this.#cellWidth, this.#cellHeight];
    let count = 0;
    for (let at = 0; at < cells.length; at++) {
      const value = cells[at]!;
      const before = shown[at]!;
      if (value === before) continue;
      count++;
      shown[at] = value;
      const x = (at % cols) * width;
      const y = Math.floor(at / cols) * height;
      if (before !== 0) context.clearRect(x, y, width, height);
      if (value === 0) continue;
      const look = value - 1;
      context.drawImage(
        this.#atlas,
        Math.floor(look / (LEVELS * 2)) * width,
        (look % (LEVELS * 2)) * height,
        width,
        height,
        x,
        y,
        width,
        height,
      );
    }
    return count;
  }
}
