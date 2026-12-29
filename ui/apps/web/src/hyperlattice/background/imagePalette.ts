import {
  createVividThemeColors,
  mixThemeRgbColors,
  readableThemeColorOn,
  themeRgbToHexColor,
  type ThemeRgbColor,
} from "@t3tools/shared/themeColors";
import { FileProblem, loadImage, typeOf } from "./files";

export function imagePalette(pixels: Uint8ClampedArray) {
  // Group nearby colors so compression noise doesn't drown out a repeated hue.
  const bins = new Map<number, { weight: number; color: ThemeRgbColor }>();
  for (let i = 0; i < pixels.length; i += 4) {
    const alpha = pixels[i + 3]! / 255;
    if (!alpha) continue;
    const r = pixels[i]!;
    const g = pixels[i + 1]!;
    const b = pixels[i + 2]!;
    const key = ((r >> 5) << 6) | ((g >> 5) << 3) | (b >> 5);
    const bin = bins.get(key) ?? { weight: 0, color: { r, g, b } };
    bin.weight += alpha;
    bin.color = mixThemeRgbColors(bin.color, { r, g, b }, alpha / bin.weight);
    bins.set(key, bin);
  }
  const ranked = [...bins.values()].sort((a, b) => b.weight - a.weight);
  const dominant = ranked[0]?.color;
  if (!dominant) throw new FileProblem("This image is fully transparent. Choose another image.");

  // Favor saturated regions, but give a single colorful pixel very little influence.
  let accent = dominant;
  let best = 0;
  for (const { weight, color } of ranked) {
    const { r, g, b } = color;
    const score = Math.sqrt(weight) * (12 + Math.max(r, g, b) - Math.min(r, g, b));
    if (score > best) {
      best = score;
      accent = color;
    }
  }

  const variant = (mode: "light" | "dark", base: number) => {
    const canvas = themeRgbToHexColor(
      mixThemeRgbColors({ r: base, g: base, b: base }, dominant, 0.12),
    );
    const ink = readableThemeColorOn(themeRgbToHexColor(accent), canvas, 4.6);
    const colors = createVividThemeColors(mode, canvas, ink);
    return {
      ...colors,
      accentForeground: readableThemeColorOn(colors.accentForeground, colors.accent, 4.5),
      messageActionForeground: readableThemeColorOn(
        colors.messageActionForeground,
        colors.messageAction,
        4.5,
      ),
    };
  };
  return { light: variant("light", 255), dark: variant("dark", 14) };
}

export async function sampleImage(file: File) {
  const type = typeOf(file);
  if (!type.startsWith("image/")) throw new FileProblem("Choose an image file.");
  const url = URL.createObjectURL(file.slice(0, file.size, type));
  try {
    const image = await loadImage(url);
    const canvas = document.createElement("canvas");
    const scale = Math.min(1, 96 / Math.max(image.naturalWidth, image.naturalHeight));
    canvas.width = Math.max(1, Math.round(image.naturalWidth * scale));
    canvas.height = Math.max(1, Math.round(image.naturalHeight * scale));
    const context = canvas.getContext("2d");
    if (!context) throw new FileProblem("This browser cannot sample image colors.");
    context.drawImage(image, 0, 0, canvas.width, canvas.height);
    return imagePalette(context.getImageData(0, 0, canvas.width, canvas.height).data);
  } finally {
    URL.revokeObjectURL(url);
  }
}
