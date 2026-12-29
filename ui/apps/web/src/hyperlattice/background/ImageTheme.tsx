import { useRef, useState } from "react";
import { ImageIcon } from "lucide-react";
import { Button } from "../../components/ui/button";
import { readThemeHalvesRaw } from "../../hooks/useTheme";
import {
  installCustomTheme,
  removeCustomTheme,
  type ThemeAppearance,
  type ThemeHalves,
} from "../../themePalette";
import { FileProblem } from "./files";
import { sampleImage } from "./imagePalette";

type Draft = { label: string; variants: Awaited<ReturnType<typeof sampleImage>> };

export function ImageTheme({
  theme,
  halves,
  select,
  setHalf,
}: {
  theme: string;
  halves: ThemeHalves | null;
  select: (id: string) => boolean;
  setHalf: (mode: ThemeAppearance, id: string | null) => boolean;
}) {
  const picker = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");
  const [undo, setUndo] = useState<{
    applied: string;
    previous: string;
    mix: ThemeHalves;
  } | null>(null);

  async function preview(file: File) {
    setBusy(true);
    setProblem("");
    setDraft(null);
    try {
      const variants = await sampleImage(file);
      const label =
        file.name
          .replace(/\.[^.]+$/, "")
          .trim()
          .slice(0, 48) || "Image theme";
      setDraft({ label, variants });
    } catch (error) {
      setProblem(
        error instanceof FileProblem ? error.message : "Can't read this image. Try another file.",
      );
    } finally {
      setBusy(false);
    }
  }

  function apply({ label, variants }: Draft) {
    try {
      const mix = readThemeHalvesRaw();
      const { id } = installCustomTheme({
        id: `image-${crypto.randomUUID()}`,
        label,
        appearance: "dark",
        colors: variants.dark,
        variants,
      });
      if (!select(id)) {
        removeCustomTheme(id);
        setProblem("Couldn't save the theme selection. Check your browser storage and retry.");
        return;
      }
      setUndo({ applied: id, previous: theme, mix });
      setProblem("");
      setDraft(null);
    } catch {
      setProblem("Couldn't save this theme. Check your browser storage and retry.");
    }
  }

  function restore() {
    if (!undo) return;
    const { previous, mix } = undo;
    if (
      !select(previous) ||
      (mix.light && !setHalf("light", mix.light)) ||
      (mix.dark && !setHalf("dark", mix.dark))
    ) {
      setProblem("Couldn't restore all theme settings. Select your preferred themes below.");
      return;
    }
    setProblem("");
    setUndo(null);
  }

  return (
    <div className="space-y-2 px-3 sm:px-4">
      <div className="flex flex-wrap items-center gap-2">
        <input
          hidden
          type="file"
          ref={picker}
          accept="image/png,image/jpeg,image/webp,image/avif,image/gif,image/svg+xml"
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (file) void preview(file);
          }}
        />
        <Button size="xs" variant="outline" disabled={busy} onClick={() => picker.current?.click()}>
          <ImageIcon />
          {busy ? "Reading image…" : "Theme from image"}
        </Button>
        <span className="text-xs text-muted-foreground">
          Processed locally. Only the theme is saved.
        </span>
      </div>
      {draft && (
        <div className="space-y-2 rounded-xl border p-3">
          <div className="truncate text-sm font-medium">{draft.label}</div>
          <div className="grid gap-2 sm:grid-cols-2">
            {(["light", "dark"] as const).map((mode) => {
              const colors = draft.variants[mode];
              return (
                <div
                  key={mode}
                  className="flex overflow-hidden rounded-lg border text-xs"
                  style={{ backgroundColor: colors.canvas, color: colors.text }}
                >
                  <div className="w-1/5 p-2" style={{ backgroundColor: colors.sidebar }}>
                    <div className="h-2 rounded-full" style={{ backgroundColor: colors.accent }} />
                  </div>
                  <div className="flex-1 space-y-2 p-3">
                    <strong>{mode === "light" ? "Light" : "Dark"} preview</strong>
                    <div
                      className="rounded-md p-2"
                      style={{
                        backgroundColor: colors.messageSurface,
                        color: colors.messageForeground,
                      }}
                    >
                      A message in your chat
                    </div>
                    <span
                      className="inline-block rounded-md px-2 py-1"
                      style={{
                        backgroundColor: colors.accent,
                        color: colors.accentForeground,
                      }}
                    >
                      Accent
                    </span>
                  </div>
                </div>
              );
            })}
          </div>
          <div className="flex gap-2">
            <Button size="xs" onClick={() => apply(draft)}>
              Apply theme
            </Button>
            <Button
              size="xs"
              variant="ghost"
              onClick={() => {
                setDraft(null);
                setProblem("");
              }}
            >
              Cancel
            </Button>
          </div>
        </div>
      )}
      {undo && theme === undo.applied && !halves?.light && !halves?.dark && (
        <div role="status" className="flex items-center gap-2 text-xs">
          Theme saved and applied.
          <Button size="xs" variant="outline" onClick={restore}>
            Undo selection
          </Button>
        </div>
      )}
      {problem && (
        <p role="alert" className="text-xs text-destructive">
          {problem}
        </p>
      )}
    </div>
  );
}
