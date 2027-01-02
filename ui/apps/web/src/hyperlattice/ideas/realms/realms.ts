export const REALMS_KEY = "hyperlattice:realms:v1";

export type Realm = { id: string; name: string };

export const DEFAULT_REALMS: readonly Realm[] = [
  { id: "work", name: "Work" },
  { id: "personal", name: "Personal" },
  { id: "open-source", name: "Open source" },
];

const DEFAULT_IDS = new Set(DEFAULT_REALMS.map(({ id }) => id));

export type RealmsState = {
  realms: Realm[];
  /** `null` shows every project. */
  selectedRealmId: string | null;
  projectRealm: Record<string, string>;
};

const empty = (): RealmsState => ({
  realms: DEFAULT_REALMS.map((realm) => ({ ...realm })),
  selectedRealmId: null,
  projectRealm: {},
});

const object = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};

const isRealm = (value: unknown): value is Realm => {
  const row = object(value);
  return typeof row.id === "string" && row.id !== "" && typeof row.name === "string" && row.name.trim() !== "";
};

/** Reads each field on its own, so one bad value does not drop the rest. */
export function parseRealms(value: unknown): RealmsState | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const stored = object(value);
  const named = new Map<string, string>();
  const extras: Realm[] = [];
  const seen = new Set<string>();
  if (Array.isArray(stored.realms)) {
    for (const entry of stored.realms) {
      if (!isRealm(entry) || seen.has(entry.id)) continue;
      seen.add(entry.id);
      const name = entry.name.trim();
      if (DEFAULT_IDS.has(entry.id)) named.set(entry.id, name);
      else extras.push({ id: entry.id, name });
    }
  }
  const realms = [
    ...DEFAULT_REALMS.map(({ id, name }) => ({ id, name: named.get(id) ?? name })),
    ...extras,
  ];
  const known = new Set(realms.map(({ id }) => id));
  const selected =
    stored.selectedRealmId === null || stored.selectedRealmId === undefined
      ? null
      : typeof stored.selectedRealmId === "string" && known.has(stored.selectedRealmId)
        ? stored.selectedRealmId
        : null;
  const projectRealm: Record<string, string> = {};
  const assigned = object(stored.projectRealm);
  for (const [key, realmId] of Object.entries(assigned)) {
    if (key !== "" && typeof realmId === "string" && known.has(realmId)) projectRealm[key] = realmId;
  }
  return { realms, selectedRealmId: selected, projectRealm };
}

const listeners = new Set<() => void>();
let current: RealmsState | undefined;
let storedValue: string | null | undefined;

function notify() {
  for (const listener of listeners) listener();
}

// A storage event can still be queued when the user changes realms in this
// window. Refresh from the last persisted state before mutations, but keep
// snapshot identity stable and retain the in-memory choice if a write fails.
function refresh(): RealmsState {
  let raw: string | null;
  try {
    raw = localStorage.getItem(REALMS_KEY);
  } catch {
    storedValue = undefined;
    return (current ??= empty());
  }
  if (current && raw === storedValue) return current;
  storedValue = raw;
  let next = empty();
  try {
    if (raw !== null) next = parseRealms(JSON.parse(raw)) ?? next;
  } catch {
    // Preserve the malformed-storage fallback.
  }
  if (current && JSON.stringify(current) === JSON.stringify(next)) return current;
  return (current = next);
}

function mutationSnapshot(): RealmsState {
  const previous = current;
  const next = refresh();
  if (previous && previous !== next) notify();
  return current ?? next;
}

function publish(next: RealmsState) {
  current = next;
  // Do not overwrite a store whose contents could not be read.
  if (storedValue !== undefined) {
    try {
      const raw = JSON.stringify(next);
      localStorage.setItem(REALMS_KEY, raw);
      storedValue = raw;
    } catch {
      // Keep the choice in memory if storage is full.
    }
  }
  notify();
}

function onStorage(event: StorageEvent) {
  if (event.key !== REALMS_KEY && event.key !== null) return;
  const previous = current;
  if (refresh() !== previous) notify();
}

export const getSnapshot = (): RealmsState =>
  listeners.size === 0 || !current ? refresh() : current;

export function subscribe(listener: () => void): () => void {
  if (listeners.size === 0) {
    if (typeof window !== "undefined") window.addEventListener("storage", onStorage);
    refresh();
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0 && typeof window !== "undefined") {
      window.removeEventListener("storage", onStorage);
    }
  };
}

export const listRealms = (): Realm[] => getSnapshot().realms.map((realm) => ({ ...realm }));

export function selectedRealm(): Realm | null {
  const { realms, selectedRealmId } = getSnapshot();
  return selectedRealmId === null ? null : (realms.find(({ id }) => id === selectedRealmId) ?? null);
}

export function setSelectedRealm(id: string | null): void {
  const state = mutationSnapshot();
  if (id !== null && !state.realms.some((realm) => realm.id === id)) return;
  if (state.selectedRealmId === id) return;
  publish({ ...state, selectedRealmId: id });
}

export function assignProject(key: string, realmId: string | null): void {
  assignProjects([key], realmId);
}

export type RealmAssignment = {
  count: number;
  before: RealmsState["projectRealm"];
  after: RealmsState["projectRealm"];
};

export function assignProjects(
  keys: Iterable<string>,
  realmId: string | null,
): RealmAssignment | null {
  const state = mutationSnapshot();
  if (realmId !== null && !state.realms.some((realm) => realm.id === realmId)) return null;
  const before = state.projectRealm;
  let after = before;
  let count = 0;
  for (const key of keys) {
    if (!key || (after[key] ?? null) === realmId) continue;
    if (after === before) after = { ...before };
    if (realmId === null) delete after[key];
    else after[key] = realmId;
    count++;
  }
  if (!count) return null;
  publish({ ...state, projectRealm: after });
  return { count, before, after };
}

export function undoAssignment(assignment: RealmAssignment): void {
  const state = mutationSnapshot();
  // A later assignment, deletion or storage event invalidates this snapshot.
  if (state.projectRealm !== assignment.after) return;
  publish({ ...state, projectRealm: assignment.before });
}

export function realmOf(key: string): Realm | null {
  const { realms, projectRealm } = getSnapshot();
  const id = projectRealm[key];
  return id === undefined ? null : (realms.find((realm) => realm.id === id) ?? null);
}

/** All projects includes every key. A chosen realm keeps only what was assigned to it. */
export function projectInSelectedRealm(key: string): boolean {
  const { selectedRealmId, projectRealm } = getSnapshot();
  return selectedRealmId === null || projectRealm[key] === selectedRealmId;
}

const slug = (name: string) =>
  name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");

export function createRealm(name: string): Realm | null {
  const trimmed = name.trim();
  if (trimmed === "") return null;
  const state = mutationSnapshot();
  const base = slug(trimmed) || "realm";
  let id = base;
  for (let n = 2; state.realms.some((realm) => realm.id === id); n++) id = `${base}-${n}`;
  const realm = { id, name: trimmed };
  publish({ ...state, realms: [...state.realms, realm] });
  return realm;
}

export function renameRealm(id: string, name: string): boolean {
  const trimmed = name.trim();
  if (trimmed === "") return false;
  const state = mutationSnapshot();
  const index = state.realms.findIndex((realm) => realm.id === id);
  if (index < 0) return false;
  if (state.realms[index]!.name === trimmed) return true;
  const realms = state.realms.map((realm, i) => (i === index ? { ...realm, name: trimmed } : realm));
  publish({ ...state, realms });
  return true;
}

/** Default realms stay. Extra ones go, and their projects become unassigned. */
export function deleteRealm(id: string): boolean {
  if (DEFAULT_IDS.has(id)) return false;
  const state = mutationSnapshot();
  if (!state.realms.some((realm) => realm.id === id)) return false;
  const projectRealm = { ...state.projectRealm };
  for (const [key, realmId] of Object.entries(projectRealm)) {
    if (realmId === id) delete projectRealm[key];
  }
  publish({
    realms: state.realms.filter((realm) => realm.id !== id),
    selectedRealmId: state.selectedRealmId === id ? null : state.selectedRealmId,
    projectRealm,
  });
  return true;
}

export const isDefaultRealm = (id: string) => DEFAULT_IDS.has(id);
