import { describe, expect, it } from "vite-plus/test";
import { parseThemeColor, themeContrastRatio, themeOklchToRgb } from "@t3tools/shared/themeColors";
import { imagePalette, sampleImage } from "./imagePalette";

const rgb = (color: string) => themeOklchToRgb(parseThemeColor(color)!.color);

describe("image themes", () => {
  it("ignores invisible pixels and rejects fully transparent artwork", () => {
    const red = [255, 0, 0, 255];
    const hidden = [0, 255, 0, 0];
    expect(imagePalette(Uint8ClampedArray.of(...hidden, ...red))).toEqual(
      imagePalette(Uint8ClampedArray.of(...red)),
    );
    expect(() => imagePalette(Uint8ClampedArray.of(...hidden))).toThrow(/transparent/);
  });

  it("uses a colorful accent on a mostly neutral image", () => {
    const gray = Array(40)
      .fill(150)
      .map((c, i) => (i % 4 === 3 ? 255 : c));
    const palette = imagePalette(Uint8ClampedArray.of(...gray, 255, 0, 0, 255));
    const accent = rgb(palette.dark.accent);
    expect(accent.r).toBeGreaterThan(accent.g);
    expect(accent.r).toBeGreaterThan(accent.b);
  });

  it("keeps both modes readable for extreme colors and monochrome images", () => {
    for (const pixel of [
      [0, 0, 0],
      [255, 255, 255],
      [127, 127, 127],
      [255, 255, 0],
      [0, 0, 255],
    ]) {
      const variants = imagePalette(Uint8ClampedArray.of(...pixel, 255));
      for (const colors of Object.values(variants)) {
        for (const [fg, bg] of [
          [colors.text, colors.canvas],
          [colors.accent, colors.canvas],
          [colors.accentForeground, colors.accent],
          [colors.messageForeground, colors.messageSurface],
          [colors.sidebarForeground, colors.sidebar],
        ] as const) {
          expect(themeContrastRatio(rgb(fg), rgb(bg))).toBeGreaterThanOrEqual(4.5);
        }
      }
    }
  });

  it("rejects non-images before decoding", async () => {
    await expect(
      sampleImage(new File(["text"], "art.txt", { type: "text/plain" })),
    ).rejects.toThrow(/image/);
  });
});
