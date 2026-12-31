import { readJson, threadKey, writeJson } from "../persist";

/** Local map of pinned-thread icons. */
export const THREAD_ICONS_STORAGE_KEY = "hyperlattice:thread-icons:v1";
const RECENT_KEY = "hyperlattice:recent-thread-icons:v1";
const RECENT_LIMIT = 4;

/**
 * Distinct lucide shapes. A pinned thread is spotted by silhouette, without the title.
 * `monitor` is the workstation and `sprout` is the spring plant from the mock.
 */
export const THREAD_ICON_PALETTE = [
  { id: "monitor", label: "Workstation" },
  { id: "sprout", label: "Spring plant" },
  { id: "rocket", label: "Rocket" },
  { id: "bug", label: "Bug" },
  { id: "book-open", label: "Book" },
  { id: "flask-conical", label: "Flask" },
  { id: "music", label: "Music" },
  { id: "camera", label: "Camera" },
  { id: "hammer", label: "Hammer" },
  { id: "globe", label: "Globe" },
  { id: "heart", label: "Heart" },
  { id: "star", label: "Star" },
  { id: "coffee", label: "Coffee" },
  { id: "key", label: "Key" },
  { id: "lightbulb", label: "Lightbulb" },
  { id: "puzzle", label: "Puzzle" },
] as const;

export type ThreadIconId = (typeof THREAD_ICON_PALETTE)[number]["id"];

export const THREAD_ICON_IDS: readonly ThreadIconId[] = THREAD_ICON_PALETTE.map(({ id }) => id);

const ICON_IDS = new Set<string>(THREAD_ICON_IDS);

export function isThreadIconId(value: unknown): value is ThreadIconId {
  return typeof value === "string" && ICON_IDS.has(value);
}

type Store = Record<string, ThreadIconId>;

const listeners = new Set<() => void>();
const threadListeners = new Map<string, Set<() => void>>();
const recentListeners = new Set<() => void>();
let recent: readonly ThreadIconId[] | undefined;
let cache: Store | undefined;
let watching = false;

function parse(value: unknown): Store | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const next: Store = {};
  for (const [key, icon] of Object.entries(value as Record<string, unknown>)) {
    if (key.length > 0 && isThreadIconId(icon)) next[key] = icon;
  }
  return next;
}

function load(): Store {
  return readJson(THREAD_ICONS_STORAGE_KEY, {}, parse);
}

function snapshot(): Store {
  // The cache outlives mounted rows, so keep it current between subscriptions.
  if (!watching && typeof window !== "undefined") {
    window.addEventListener("storage", onStorage);
    watching = true;
  }
  return (cache ??= load());
}

function notify(key?: string) {
  for (const listener of listeners) listener();
  if (key !== undefined) {
    threadListeners.get(key)?.forEach((listener) => listener());
  }
}

function save(key: string, next: Store) {
  cache = next;
  writeJson(THREAD_ICONS_STORAGE_KEY, next);
  notify(key);
}

function onStorage(event: StorageEvent) {
  if ((event.key === RECENT_KEY || event.key === null) && recent !== undefined) {
    recent = undefined;
    recentListeners.forEach((listener) => listener());
  }
  if (event.key !== THREAD_ICONS_STORAGE_KEY && event.key !== null) return;
  const previous = cache;
  cache = load();
  for (const [key, callbacks] of threadListeners) {
    if (previous?.[key] !== cache[key]) callbacks.forEach((listener) => listener());
  }
  notify();
}

export function getRecentIcons(): readonly ThreadIconId[] {
  snapshot();
  return (recent ??= readJson<ThreadIconId[]>(RECENT_KEY, [], (value) =>
    Array.isArray(value) ? [...new Set(value.filter(isThreadIconId))].slice(0, RECENT_LIMIT) : null,
  ));
}

export function subscribeRecentIcons(listener: () => void) {
  recentListeners.add(listener);
  return () => {
    recentListeners.delete(listener);
  };
}

/** Persist key for a thread: `environmentId/threadId`. */
export function keyForThread(environmentId: string, threadId: string): string {
  return threadKey(environmentId, threadId);
}

/** Chosen icon for this thread, or `null` when none is set. */
export function getThreadIcon(key: string): ThreadIconId | null {
  return snapshot()[key] ?? null;
}

/** Store a palette icon for this thread. Unknown ids are ignored. */
export function setThreadIcon(key: string, icon: string): void {
  if (key.length === 0 || !isThreadIconId(icon)) return;
  const current = snapshot();
  if (current[key] !== icon) save(key, { ...current, [key]: icon });
  const history = getRecentIcons();
  if (history[0] === icon) return;
  recent = [icon, ...history.filter((id) => id !== icon)].slice(0, RECENT_LIMIT);
  writeJson(RECENT_KEY, recent);
  recentListeners.forEach((listener) => listener());
}

/** Drop the icon for this thread. */
export function clearThreadIcon(key: string): void {
  const current = snapshot();
  if (!(key in current)) return;
  const next = { ...current };
  delete next[key];
  save(key, next);
}

export function subscribeThreadIcons(listener: () => void, key?: string): () => void {
  snapshot();
  const callbacks =
    key === undefined ? listeners : (threadListeners.get(key) ?? new Set<() => void>());
  if (key !== undefined && !callbacks.size) threadListeners.set(key, callbacks);
  callbacks.add(listener);
  return () => {
    callbacks.delete(listener);
    if (key !== undefined && callbacks.size === 0) threadListeners.delete(key);
  };
}

/** Whole map, for tests and debugging. */
export function readThreadIcons(): Store {
  return { ...snapshot() };
}

export const get = getThreadIcon;
export const set = setThreadIcon;
export const clear = clearThreadIcon;
