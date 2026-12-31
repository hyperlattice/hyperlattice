/** Survives restarts. A pinned browser tab reopens at this URL. */
export const PINNED_TABS_STORAGE_KEY = "hyperlattice:pinned-tabs:v1";

export interface PinnedTab {
  readonly threadKey: string;
  readonly url: string;
  readonly title?: string;
  readonly nickname?: string;
  readonly environmentId?: string;
  readonly threadId?: string;
}

interface StoredPinnedTabs {
  readonly tabs: readonly PinnedTab[];
  readonly byThread: ReadonlyMap<string, ReadonlyMap<string, PinnedTab>>;
}

const EMPTY: StoredPinnedTabs = { tabs: [], byThread: new Map() };
let cachedRaw: string | null = null;
let cached = EMPTY;

export function normalizePinnedUrl(url: string): string {
  return url.trim();
}

export function pinnedUrlKey(url: string): string {
  const trimmed = normalizePinnedUrl(url);
  try {
    return new URL(trimmed).href;
  } catch {
    return trimmed;
  }
}

function parseTab(value: unknown): PinnedTab | null {
  if (value === null || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  if (typeof record.threadKey !== "string" || record.threadKey.trim() === "") return null;
  if (typeof record.url !== "string") return null;
  const url = normalizePinnedUrl(record.url);
  if (url === "") return null;
  const nickname = typeof record.nickname === "string" ? record.nickname.trim() : "";
  const tab: PinnedTab = {
    threadKey: record.threadKey,
    url,
    ...(nickname ? { nickname } : {}),
    ...(typeof record.title === "string" && record.title.trim() !== ""
      ? { title: record.title }
      : {}),
    ...(typeof record.environmentId === "string" && record.environmentId !== ""
      ? { environmentId: record.environmentId }
      : {}),
    ...(typeof record.threadId === "string" && record.threadId !== ""
      ? { threadId: record.threadId }
      : {}),
  };
  return tab;
}

function parseStored(value: unknown): StoredPinnedTabs | null {
  if (value === null || typeof value !== "object") return null;
  const tabsValue = Array.isArray(value)
    ? value
    : Array.isArray((value as { tabs?: unknown }).tabs)
      ? (value as { tabs: unknown[] }).tabs
      : null;
  if (tabsValue === null) return null;
  const tabs: PinnedTab[] = [];
  const byThread = new Map<string, Map<string, PinnedTab>>();
  for (const entry of tabsValue) {
    const tab = parseTab(entry);
    if (!tab) continue;
    let thread = byThread.get(tab.threadKey);
    if (!thread) {
      thread = new Map();
      byThread.set(tab.threadKey, thread);
    }
    const key = pinnedUrlKey(tab.url);
    if (thread.has(key)) continue;
    thread.set(key, tab);
    tabs.push(Object.freeze(tab));
  }
  return { tabs, byThread };
}

type SaveAction = "pin" | "unpin" | "pause" | "nickname";
type SaveErrorListener = (threadKey: string, action: SaveAction) => void;
const saveErrorListeners = new Set<SaveErrorListener>();

export function subscribeToPinSaveErrors(listener: SaveErrorListener) {
  saveErrorListeners.add(listener);
  return () => {
    saveErrorListeners.delete(listener);
  };
}

function saveFailed(threadKey: string, action: SaveAction): false {
  for (const listener of saveErrorListeners) listener(threadKey, action);
  return false;
}

function save(key: string, value: unknown, threadKey: string, action: SaveAction): boolean {
  try {
    localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch {
    return saveFailed(threadKey, action);
  }
}

// Distinguish inaccessible storage from an empty store before modifying pins.
function readStored(): StoredPinnedTabs | null {
  let raw: string | null;
  try {
    raw = localStorage.getItem(PINNED_TABS_STORAGE_KEY);
  } catch {
    return null;
  }
  if (raw !== cachedRaw) {
    try {
      cached = raw === null ? EMPTY : (parseStored(JSON.parse(raw)) ?? EMPTY);
    } catch {
      cached = EMPTY;
    }
    cachedRaw = raw;
  }
  return cached;
}

const listeners = new Set<() => void>();
// Failure feedback belongs to this window and the current lifetime of a pin.
const failed = new Set<string>();

function failureKey(threadKey: string, url: string): string {
  return `${threadKey}\0${pinnedUrlKey(url)}`;
}

export function pinFailed(threadKey: string, url: string): boolean {
  return failed.has(failureKey(threadKey, url));
}

export function setPinFailed(threadKey: string, url: string, value: boolean): void {
  const key = failureKey(threadKey, url);
  if (failed.has(key) === value) return;
  if (value) failed.add(key);
  else failed.delete(key);
  for (const listener of listeners) listener();
}

function pruneFailures(): void {
  if (!failed.size) return;
  const stored = readStored();
  if (!stored) return;
  for (const key of failed) {
    const split = key.indexOf("\0");
    if (!stored.byThread.get(key.slice(0, split))?.has(key.slice(split + 1))) failed.delete(key);
  }
}

export function resetPinFailuresForTests(): void {
  failed.clear();
}

const PAUSED_PREFIX = "hyperlattice:pinned-tabs-paused:v1:";

function readPaused(threadKey: string): boolean | null {
  try {
    return localStorage.getItem(PAUSED_PREFIX + threadKey)?.trim() === "true";
  } catch {
    return null;
  }
}

export function isReopenPaused(threadKey: string): boolean {
  return readPaused(threadKey) ?? false;
}

export function setReopenPaused(threadKey: string, paused: boolean): void {
  const current = readPaused(threadKey);
  if (current === null) {
    saveFailed(threadKey, "pause");
    return;
  }
  if (current === paused || !save(PAUSED_PREFIX + threadKey, paused, threadKey, "pause")) return;
  for (const listener of listeners) listener();
}

export function subscribeToPins(listener: () => void) {
  const onStorage = (event: StorageEvent) => {
    if (
      event.key === null ||
      event.key === PINNED_TABS_STORAGE_KEY ||
      event.key.startsWith(PAUSED_PREFIX)
    ) {
      pruneFailures();
      listener();
    }
  };
  listeners.add(listener);
  window.addEventListener("storage", onStorage);
  return () => {
    listeners.delete(listener);
    window.removeEventListener("storage", onStorage);
  };
}

function writeStored(tabs: readonly PinnedTab[], threadKey: string, action: SaveAction): boolean {
  if (!save(PINNED_TABS_STORAGE_KEY, { tabs }, threadKey, action)) return false;
  pruneFailures();
  for (const listener of listeners) listener();
  return true;
}

function identityFromThreadKey(threadKey: string): {
  environmentId?: string;
  threadId?: string;
} {
  const colon = threadKey.indexOf(":");
  if (colon > 0 && colon < threadKey.length - 1) {
    return { environmentId: threadKey.slice(0, colon), threadId: threadKey.slice(colon + 1) };
  }
  const slash = threadKey.indexOf("/");
  if (slash > 0 && slash < threadKey.length - 1) {
    return { environmentId: threadKey.slice(0, slash), threadId: threadKey.slice(slash + 1) };
  }
  return {};
}

/** Pin a browser tab so it reopens after a restart at the same URL. */
export function pin(threadKey: string, url: string, title?: string): PinnedTab | null {
  const key = threadKey.trim();
  const normalized = normalizePinnedUrl(url);
  if (key === "" || normalized === "") return null;
  const stored = readStored();
  if (!stored) {
    saveFailed(key, "pin");
    return null;
  }
  const existing = stored.byThread.get(key)?.get(pinnedUrlKey(normalized));
  const identity = identityFromThreadKey(key);
  const nextTitle = title?.trim() ? title : existing?.title;
  const next: PinnedTab = {
    threadKey: key,
    url: existing?.url ?? normalized,
    ...(existing?.nickname ? { nickname: existing.nickname } : {}),
    ...(nextTitle ? { title: nextTitle } : {}),
    ...(existing?.environmentId || identity.environmentId
      ? { environmentId: existing?.environmentId ?? identity.environmentId }
      : {}),
    ...(existing?.threadId || identity.threadId
      ? { threadId: existing?.threadId ?? identity.threadId }
      : {}),
  };
  if (
    existing &&
    existing.title === next.title &&
    existing.environmentId === next.environmentId &&
    existing.threadId === next.threadId
  ) {
    return existing;
  }
  const tabs = existing
    ? stored.tabs.map((tab) => (tab === existing ? next : tab))
    : [...stored.tabs, next];
  return writeStored(tabs, key, "pin") ? next : null;
}

/** Update metadata in place so a stale editor can never re-pin a removed URL. */
export function trySetPinNickname(threadKey: string, url: string, value: string): boolean {
  const stored = readStored();
  if (!stored) return saveFailed(threadKey, "nickname");
  const pin = stored.byThread.get(threadKey)?.get(pinnedUrlKey(url));
  const nickname = value.trim();
  if (!pin || (pin.nickname ?? "") === nickname) return true;
  const { nickname: _previous, ...original } = pin;
  const updated = nickname ? { ...original, nickname } : original;
  return writeStored(
    stored.tabs.map((tab) => (tab === pin ? updated : tab)),
    threadKey,
    "nickname",
  );
}

export function setPinNickname(threadKey: string, url: string, value: string): void {
  trySetPinNickname(threadKey, url, value);
}

function tryUnpin(threadKey: string, url: string): boolean {
  const stored = readStored();
  if (!stored) return saveFailed(threadKey, "unpin");
  const pin = stored.byThread.get(threadKey)?.get(pinnedUrlKey(url));
  if (!pin) return true;
  return writeStored(
    stored.tabs.filter((tab) => tab !== pin),
    threadKey,
    "unpin",
  );
}

export function unpin(threadKey: string, url: string): void {
  tryUnpin(threadKey, url);
}

export function togglePin(threadKey: string, url: string, title?: string): boolean {
  if (isPinned(threadKey, url)) {
    return !tryUnpin(threadKey, url);
  }
  return pin(threadKey, url, title) !== null;
}

export function listPinned(threadKey: string): PinnedTab[] {
  const thread = readStored()?.byThread.get(threadKey);
  return thread ? [...thread.values()] : [];
}

export function allPinned(): PinnedTab[] {
  return [...(readStored() ?? EMPTY).tabs];
}

export function isPinned(threadKey: string, url: string): boolean {
  return readStored()?.byThread.get(threadKey)?.has(pinnedUrlKey(url)) ?? false;
}

export function pinnedUrlsMatch(left: string, right: string): boolean {
  return pinnedUrlKey(left) === pinnedUrlKey(right);
}
