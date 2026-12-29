/** What people choose for the picture behind the app. It is kept in this browser only. */

export const SCENES = ["lattice", "stars", "waves", "contours", "rain"] as const;
export type SceneName = (typeof SCENES)[number];

/** `animation` is a picture that moves, such as a GIF. */
export type FileKind = "image" | "animation" | "video";
export type Own =
  | { readonly kind: FileKind; readonly id: string; readonly name: string }
  | { readonly kind: "text"; readonly text: string };

export interface BackgroundOptions {
  readonly show: "none" | SceneName | "own";
  readonly area: "window" | "chat";
  readonly fit: "contain" | "cover";
  /** Percent. */
  readonly strength: number;
  /** Percent of the normal speed. 0 is a still picture. */
  readonly speed: number;
  /** Pixels. For pictures and videos shown as they are. */
  readonly blur: number;
  /** Pixels. The size of the characters, except for pasted art, which fills the window. */
  readonly size: number;
  readonly own: Own | null;
  /** Draw a picture or video with characters. */
  readonly ascii: boolean;
  /** Characters take the colors of the picture instead of the theme's. */
  readonly colors: boolean;
  /** Pasted ASCII art moves a little. */
  readonly drift: boolean;
  /** Move although the system asks for less motion. */
  readonly motion: boolean;
}

export const LIMITS = {
  strength: { min: 10, max: 100, step: 5 },
  speed: { min: 0, max: 200, step: 10 },
  blur: { min: 0, max: 40, step: 2 },
  size: { min: 9, max: 28, step: 1 },
} as const;

export const DEFAULTS: BackgroundOptions = {
  show: "none",
  area: "window",
  fit: "cover",
  strength: 70,
  speed: 100,
  blur: 0,
  size: 14,
  own: null,
  ascii: false,
  colors: false,
  drift: true,
  motion: false,
};

/** Keeps local storage, which all settings share, from filling up. */
export const MAX_TEXT_LENGTH = 100_000;

const object = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};

function parseOwn(value: unknown): Own | null {
  const own = object(value);
  if (own.kind === "text") {
    return typeof own.text === "string" && own.text.trim() !== ""
      ? { kind: "text", text: own.text.slice(0, MAX_TEXT_LENGTH) }
      : null;
  }
  if (own.kind !== "image" && own.kind !== "animation" && own.kind !== "video") return null;
  if (typeof own.id !== "string" || own.id === "") return null;
  return { kind: own.kind, id: own.id, name: typeof own.name === "string" ? own.name : "" };
}

/** Reads each option on its own, so one that is wrong or missing does not reset the others. */
export function parseOptions(stored: string | null): BackgroundOptions {
  let value: Record<string, unknown> = {};
  try {
    value = object(JSON.parse(stored ?? "null"));
  } catch {
    // Someone else's or half-written text: start from the defaults.
  }
  const number = (key: keyof typeof LIMITS) => {
    const { min, max } = LIMITS[key];
    const given = value[key];
    return typeof given === "number" && Number.isFinite(given)
      ? Math.round(Math.min(max, Math.max(min, given)))
      : DEFAULTS[key];
  };
  const flag = (key: "ascii" | "colors" | "drift" | "motion") => {
    const given = value[key];
    return typeof given === "boolean" ? given : DEFAULTS[key];
  };
  const own = parseOwn(value.own);
  const scene = SCENES.find((name) => name === value.show);
  return {
    show: scene ?? (value.show === "own" && own !== null ? "own" : "none"),
    area: value.area === "chat" ? "chat" : "window",
    fit: value.fit === "contain" ? "contain" : "cover",
    strength: number("strength"),
    speed: number("speed"),
    blur: number("blur"),
    size: number("size"),
    own,
    ascii: flag("ascii"),
    colors: flag("colors"),
    drift: flag("drift"),
    motion: flag("motion"),
  };
}

/** Nothing is behind the app yet while someone still has to choose a file of their own. */
export const isShown = ({ show, own }: BackgroundOptions) =>
  show !== "none" && (show !== "own" || own !== null);

const STORAGE_KEY = "hyperlattice:background:v1";
const listeners = new Set<() => void>();
let current: BackgroundOptions | undefined;

function read(): BackgroundOptions {
  try {
    return parseOptions(localStorage.getItem(STORAGE_KEY));
  } catch {
    return DEFAULTS;
  }
}

function changed(next: BackgroundOptions) {
  current = next;
  for (const listener of listeners) listener();
}

/** The app's other windows write to the same storage. */
function onStorage(event: StorageEvent) {
  if (event.key === STORAGE_KEY || event.key === null) changed(read());
}

export const getOptions = (): BackgroundOptions => (current ??= read());

/** `false` if it holds only until the app is closed. */
export function setOptions(change: Partial<BackgroundOptions>): boolean {
  const next = { ...getOptions(), ...change };
  let saved = true;
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    saved = false;
  }
  changed(next);
  return saved;
}

export function subscribeOptions(listener: () => void): () => void {
  if (listeners.size === 0) window.addEventListener("storage", onStorage);
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) window.removeEventListener("storage", onStorage);
  };
}
