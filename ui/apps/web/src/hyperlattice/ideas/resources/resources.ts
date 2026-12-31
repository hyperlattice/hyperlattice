/** Extra links and files someone attaches to a thread. Kept in this browser only. */

import { classifyResource, type Resource, resourceKey } from "./extractResources";

export const RESOURCES_KEY = "hyperlattice:resources:v1";
export const MAX_PER_THREAD = 50;

type Store = Record<string, Resource[]>;
type Snapshot = readonly Resource[];
const EMPTY: Snapshot = [];
const listeners = new Set<(store: Store) => void>();
let cache: { raw: string | null; store: Store } | undefined;

function sameItems(a: Snapshot, b: Snapshot): boolean {
  return (
    a === b ||
    (a.length === b.length &&
      a.every((item, i) => item.value === b[i]?.value && item.kind === b[i]?.kind))
  );
}

// Always check storage, even if a different window's storage event hasn't arrived yet.
function readStore(): Store | null {
  try {
    const raw = localStorage.getItem(RESOURCES_KEY);
    if (cache && raw === cache.raw) return cache.store;
    const store = raw === null ? {} : parseStore(JSON.parse(raw));
    if (!store) return null;
    for (const [key, items] of Object.entries(store)) {
      const previous = cache?.store[key];
      if (previous && sameItems(previous, items)) store[key] = previous;
    }
    cache = { raw, store };
    return store;
  } catch {
    return null;
  }
}

export function extrasOf(threadKey: string): Snapshot {
  return (readStore() ?? cache?.store)?.[threadKey] ?? EMPTY;
}

function refresh(store: Store) {
  for (const listener of listeners) listener(store);
}

function onStorage(event: StorageEvent) {
  if (event.key !== RESOURCES_KEY && event.key !== null) return;
  const store = readStore();
  if (store) refresh(store);
}

export function subscribeExtras(threadKey: string, listener: () => void): () => void {
  let previous = extrasOf(threadKey);
  const check = (store: Store) => {
    const current = store[threadKey] ?? EMPTY;
    if (sameItems(previous, current)) return;
    previous = current;
    listener();
  };
  if (!listeners.size && typeof window !== "undefined") {
    window.addEventListener("storage", onStorage);
  }
  listeners.add(check);
  return () => {
    listeners.delete(check);
    if (!listeners.size && typeof window !== "undefined") {
      window.removeEventListener("storage", onStorage);
    }
  };
}

function save(next: Store): boolean {
  try {
    const raw = JSON.stringify(next);
    localStorage.setItem(RESOURCES_KEY, raw);
    cache = { raw, store: next };
  } catch {
    return false;
  }
  refresh(next);
  return true;
}

// Serialize the entire read/modify/write across windows when Web Locks are available.
export async function editExtras<T>(edit: () => T): Promise<T | null> {
  try {
    if (typeof navigator === "undefined" || !navigator.locks) return edit();
    return await navigator.locks.request(RESOURCES_KEY, edit);
  } catch {
    return null;
  }
}

// Check the whole line. URL parsing alone accepts spaces in a URL's path,
// and a sentence ending in a filename can look like a relative path.
function manualResource(line: string): Resource | null {
  if (/[\t\r\n]/.test(line)) return null;
  const quoted = line.length > 1 && line.startsWith('"') && line.endsWith('"');
  if (quoted) line = line.slice(1, -1).trim();
  if (/^[a-z][\w+.-]*:/i.test(line) && !/^[a-z]:[\\/]/i.test(line)) {
    if (!/^(?:https?|file):\/\/\S+$/i.test(line)) return null;
  } else if (!quoted && /\s/.test(line) && !/^[^\s]*[\\/]/.test(line)) {
    // Quote ambiguous names like "My Notes.md" or prefix them with ./.
    return null;
  }
  const resource = classifyResource(line);
  // File URLs are stored as decoded paths. They must survive a store reload.
  if (resource?.kind === "file" && resource.value !== line) {
    const restored = classifyResource(resource.value);
    if (!restored || resourceKey(restored) !== resourceKey(resource)) return null;
  }
  return resource;
}

export function previewAttachments(raw: string, existing: Snapshot) {
  const seen = new Set(existing.map(resourceKey));
  const additions: Resource[] = [];
  const invalid: number[] = [];
  const rejected: string[] = [];
  let duplicates = 0;
  let links = 0;
  for (const [index, rawLine] of raw.split(/\r\n?|\n/).entries()) {
    const line = rawLine.trim();
    if (!line) continue;
    const resource = manualResource(line);
    if (!resource) {
      invalid.push(index + 1);
      rejected.push(rawLine);
      continue;
    }
    const key = resourceKey(resource);
    if (seen.has(key)) {
      duplicates++;
      continue;
    }
    seen.add(key);
    additions.push(resource);
    if (resource.kind === "url") links++;
  }
  return { additions, duplicates, invalid, rejected, links };
}

export function attachPreview(threadKey: string, additions: Snapshot) {
  return editExtras(() => {
    if (!threadKey.trim()) return null;
    const current = readStore();
    if (!current) return null;
    const existing = current[threadKey] ?? [];
    const attached = new Set(existing.map(resourceKey));
    const pending = additions.filter((item) => !attached.has(resourceKey(item)));
    if (existing.length + pending.length > MAX_PER_THREAD) return "full";
    if (pending.length && !save({ ...current, [threadKey]: [...existing, ...pending] })) {
      return null;
    }
    return { saved: pending.length };
  });
}

/** Undo inserts just the removed item into the latest list, preserving subsequent edits. */
export function attachToThread(threadKey: string, raw: string, index?: number): Resource | null {
  if (!threadKey.trim()) return null;
  const resource = classifyResource(raw);
  if (!resource) return null;
  const current = readStore();
  if (!current) return null;
  const existing = current[threadKey] ?? [];
  if (existing.some((entry) => resourceKey(entry) === resourceKey(resource))) return resource;
  if (existing.length >= MAX_PER_THREAD) return null;
  const items = [...existing];
  items.splice(index ?? items.length, 0, resource);
  return save({ ...current, [threadKey]: items }) ? resource : null;
}

export type DetachedResource = { value: string; index: number };

export function detachFromThread(
  threadKey: string,
  value: string,
): DetachedResource | "absent" | null {
  const current = readStore();
  if (!current) return null;
  const existing = current[threadKey] ?? [];
  const index = existing.findIndex((entry) => entry.value === value);
  if (index < 0) return "absent";
  const next = { ...current };
  if (existing.length === 1) delete next[threadKey];
  else next[threadKey] = existing.filter((_, i) => i !== index);
  return save(next) ? { value, index } : null;
}

function parseStore(value: unknown): Store | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const store: Store = {};
  for (const [threadKey, entries] of Object.entries(value)) {
    if (threadKey.length === 0 || !Array.isArray(entries)) continue;
    const kept: Resource[] = [];
    const seen = new Set<string>();
    for (const entry of entries) {
      const resource = parseResource(entry);
      if (!resource) continue;
      const key = resourceKey(resource);
      if (seen.has(key)) continue;
      seen.add(key);
      kept.push(resource);
      if (kept.length === MAX_PER_THREAD) break;
    }
    if (kept.length > 0) store[threadKey] = kept;
  }
  return store;
}

function parseResource(value: unknown): Resource | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const record = value as { kind?: unknown; value?: unknown };
  if (record.kind !== "url" && record.kind !== "file") return null;
  if (typeof record.value !== "string") return null;
  const classified = classifyResource(record.value);
  if (!classified || classified.kind !== record.kind) return null;
  return classified;
}

/** Tests start from an empty store. */
export function resetResourcesForTests(): void {
  cache = undefined;
}
