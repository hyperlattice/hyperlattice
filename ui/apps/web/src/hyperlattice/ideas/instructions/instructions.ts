/** Per-checkout rules kept on this device and sent with the first message of a thread. */

export const STORAGE_KEY = "hyperlattice:instructions:v1";

const START = "----- Project instructions -----";
const END = "----- End project instructions -----";

type Instructions = { text: string; enabled: boolean };
type Store = Record<string, Instructions>;

const listeners = new Set<() => void>();

export function subscribeInstructions(listener: () => void) {
  function refresh(event: StorageEvent) {
    if (event.key === STORAGE_KEY || event.key === null) listener();
  }
  listeners.add(listener);
  window.addEventListener("storage", refresh);
  return () => {
    listeners.delete(listener);
    window.removeEventListener("storage", refresh);
  };
}

const pending = new Map<string, Instructions>();
let cachedRaw: string | null = null;
let cachedStore: Store = {};

function readStore(): Store {
  const raw = localStorage.getItem(STORAGE_KEY);
  if (raw === cachedRaw) return cachedStore;

  const store: Store = {};
  let value: unknown;
  try {
    value = raw === null ? null : JSON.parse(raw);
  } catch {
    // Let the next save replace malformed JSON.
    value = null;
  }
  if (value && typeof value === "object" && !Array.isArray(value)) {
    for (const [key, entry] of Object.entries(value as Record<string, unknown>)) {
      // Existing string entries were already active before the switch was added.
      if (typeof entry === "string") {
        store[key] = { text: entry, enabled: true };
      } else if (
        entry && typeof entry === "object" &&
        "text" in entry && typeof entry.text === "string" &&
        "enabled" in entry && typeof entry.enabled === "boolean"
      ) {
        store[key] = { text: entry.text, enabled: entry.enabled };
      }
    }
  }
  cachedRaw = raw;
  cachedStore = store;
  return store;
}

export function readSettings(projectKey: string): Instructions {
  const draft = pending.get(projectKey);
  if (draft) return draft;
  try {
    const saved = readStore()[projectKey];
    if (saved) return saved;
  } catch {
    // Storage may be unavailable.
  }
  return { text: "", enabled: false };
}

export function readInstructions(projectKey: string): string {
  return readSettings(projectKey).text;
}

/** Make typing visible to an immediate send before the field's delayed save. */
export function stageInstructions(projectKey: string, settings: Instructions) {
  pending.set(projectKey, settings);
  for (const listener of listeners) listener();
}

export function hasPendingInstructions(projectKey: string): boolean {
  return pending.has(projectKey);
}

export function flushInstructions(projectKey: string): boolean {
  const draft = pending.get(projectKey);
  return !draft || writeInstructions(projectKey, draft.text, draft.enabled);
}

export function writeInstructions(projectKey: string, text: string, enabled = true): boolean {
  // A failed write must still take precedence over older rules after the field unmounts.
  stageInstructions(projectKey, { text, enabled });
  try {
    const store = readStore();
    const previous = store[projectKey];
    const normalized = text.trim() ? text : "";
    if ((previous?.text ?? "") === normalized && (previous?.enabled ?? false) === enabled) {
      pending.delete(projectKey);
      return true;
    }

    const next = { ...store };
    if (!normalized && !enabled) delete next[projectKey];
    else next[projectKey] = { text: normalized, enabled };
    const raw = JSON.stringify(next);
    localStorage.setItem(STORAGE_KEY, raw);
    cachedRaw = raw;
    cachedStore = next;
    pending.delete(projectKey);
    return true;
  } catch {
    return false;
  }
}

export function applyToFirstMessage(
  projectKey: string,
  userPrompt: string,
  isFirstMessage: boolean,
): string {
  if (!isFirstMessage) return userPrompt;
  const { enabled, text } = readSettings(projectKey);
  const instructions = text.trim();
  if (!enabled || !instructions) return userPrompt;
  return `${START}\n${instructions}\n${END}\n\n${userPrompt}`;
}
