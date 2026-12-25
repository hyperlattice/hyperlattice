import { expect, it, vi } from "vite-plus/test";

import { Glyphs } from "./glyphs";
import { startBackground } from "./layer";
import { setOptions } from "./options";

it("draws the same picture cell by cell and by copying pixels", () => {
  const make = (byPixels: boolean) => {
    const glyphs = new Glyphs(document.createElement("canvas"), () => {});
    glyphs.byPixels = byPixels;
    glyphs.setup(203, 111, 14, [..." .:+#@W"], { text: "#ddd", primary: "#fa7" });
    return glyphs;
  };
  const both = [make(false), make(true)] as const;
  // The second round changes some cells, empties some and leaves the rest.
  for (const round of [1, 2]) {
    for (const glyphs of both) {
      glyphs.grid.cells.forEach((_, at, cells) => {
        cells[at] = at % (round + 2) === 0 ? 0 : 1 + ((at * (at % 5 === 0 ? round : 1)) % 168);
      });
      expect(glyphs.paint()).toBeGreaterThan(0);
    }
  }
  const [drawn, copied] = both.map(({ canvas }) => {
    const { data } = canvas.getContext("2d")!.getImageData(0, 0, canvas.width, canvas.height);
    return data;
  });
  expect(drawn!.some((value) => value > 0)).toBe(true);
  expect(copied!.every((value, at) => Math.abs(value - drawn![at]!) <= 2)).toBe(true);
});

it("shows a background once its code is there, unless it was turned off before that", async () => {
  const root = document.documentElement;
  const layers = () => document.querySelectorAll("[data-backdrop=page] canvas").length;
  startBackground();
  expect(root.dataset.hyperlatticeBackground).toBeUndefined();
  setOptions({ show: "stars" });
  expect(root.dataset.hyperlatticeBackground).toBe("window");
  setOptions({ show: "none" });
  expect(root.dataset.hyperlatticeBackground).toBeUndefined();
  await import("./backdrop");
  await new Promise(requestAnimationFrame);
  expect(layers()).toBe(0);
  setOptions({ show: "waves" });
  await vi.waitFor(() => expect(layers()).toBe(1));
  setOptions({ show: "none" });
  expect(layers()).toBe(0);
});
