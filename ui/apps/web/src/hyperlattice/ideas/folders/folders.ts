/** Virtual folders that group sidebar projects. A project sits in at most one folder. */

import { projectKey, readJson } from "../persist";

export const FOLDERS_STORAGE_KEY = "hyperlattice:folders:v1";

export type Folder = {
  id: string;
  name: string;
  collapsed: boolean;
  projectKeys: string[];
};

const listeners = new Set<() => void>();
let snapshot: Folder[] | null = null;
let storedValue: string | null | undefined;
type UndoLabel = "Project moved" | "Folder deleted";
let undo: { label: UndoLabel; before: Folder[]; after: Folder[] } | null = null;

function newId(): string {
  return globalThis.crypto?.randomUUID?.() ?? `folder-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

function cleanName(name: string): string | null {
  const trimmed = name.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function uniqueKeys(keys: readonly string[]): string[] {
  const seen = new Set<string>();
  const next: string[] = [];
  for (const key of keys) {
    if (typeof key !== "string" || key.length === 0 || seen.has(key)) continue;
    seen.add(key);
    next.push(key);
  }
  return next;
}

/** Drop broken rows, keep the first folder that claims a project. */
export function parseFolders(value: unknown): Folder[] | null {
  if (!Array.isArray(value)) return null;
  const folders: Folder[] = [];
  const claimed = new Set<string>();
  const ids = new Set<string>();
  for (const row of value) {
    if (row == null || typeof row !== "object") continue;
    const item = row as Record<string, unknown>;
    if (typeof item.id !== "string" || item.id.length === 0 || ids.has(item.id)) continue;
    if (typeof item.name !== "string") continue;
    const name = cleanName(item.name);
    if (name == null) continue;
    if (typeof item.collapsed !== "boolean") continue;
    if (!Array.isArray(item.projectKeys)) continue;
    const projectKeys: string[] = [];
    for (const key of uniqueKeys(item.projectKeys.filter((entry): entry is string => typeof entry === "string"))) {
      if (claimed.has(key)) continue;
      claimed.add(key);
      projectKeys.push(key);
    }
    ids.add(item.id);
    folders.push({ id: item.id, name, collapsed: item.collapsed, projectKeys });
  }
  return folders;
}

export function loadFolders(): Folder[] {
  return readJson(FOLDERS_STORAGE_KEY, [], parseFolders);
}

export function saveFolders(folders: readonly Folder[]): void {
  setFolders(folders);
}

// Read the current value, since a storage event may still be queued. Remember the
// last successful read/write separately so a failed write survives in memory.
function refresh(): Folder[] {
  let raw: string | null;
  try {
    raw = localStorage.getItem(FOLDERS_STORAGE_KEY);
  } catch {
    storedValue = undefined;
    return (snapshot ??= []);
  }
  if (snapshot && raw === storedValue) return snapshot;
  storedValue = raw;
  let next: Folder[] = [];
  try {
    if (raw !== null) next = parseFolders(JSON.parse(raw)) ?? [];
  } catch {
    // Use the same fallback as loadFolders for malformed JSON.
  }
  if (snapshot && JSON.stringify(snapshot) === JSON.stringify(next)) return snapshot;
  undo = null;
  snapshot = next;
  return next;
}

function update(change: (current: Folder[]) => Folder[], label?: UndoLabel): Folder[] {
  const previous = snapshot;
  const current = refresh();
  const next = change(current);
  const value = JSON.stringify(next);
  if (value === JSON.stringify(current)) {
    if (previous && previous !== current) notify();
    return current;
  }
  if (storedValue !== undefined && value !== storedValue) {
    try {
      localStorage.setItem(FOLDERS_STORAGE_KEY, value);
      storedValue = value;
    } catch {
      // Keep the change in this window if storage is full.
    }
  }
  snapshot = next;
  undo = label ? { label, before: current, after: next } : null;
  notify();
  return next;
}

export function folderUndoLabel(folders: readonly Folder[]): UndoLabel | undefined {
  return undo?.after === folders ? undo.label : undefined;
}

export function undoFolderChange(expected: readonly Folder[]): void {
  // Both the rendered action and the freshly read state must still match.
  update((current) => (current === expected && undo?.after === current ? undo.before : current));
}

export function getFolders(): Folder[] {
  return listeners.size === 0 || !snapshot ? refresh() : snapshot;
}

export function setFolders(folders: readonly Folder[]): Folder[] {
  const cached = snapshot;
  return update((current) => (folders === cached ? current : parseFolders(folders) ?? []));
}

function notify() {
  for (const listener of listeners) listener();
}

function onStorage(event: StorageEvent) {
  if (event.key !== null && event.key !== FOLDERS_STORAGE_KEY) return;
  const previous = snapshot;
  if (refresh() !== previous) notify();
}

export function subscribeFolders(listener: () => void): () => void {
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

/** Forget the in-memory copy so the next read comes from storage. Tests use this. */
export function resetFoldersCache(): void {
  snapshot = null;
  storedValue = undefined;
  undo = null;
}

export function createFolder(folders: readonly Folder[], name: string): Folder[] {
  const cleaned = cleanName(name);
  if (cleaned == null) return [...folders];
  return [...folders, { id: newId(), name: cleaned, collapsed: false, projectKeys: [] }];
}

export function renameFolder(folders: readonly Folder[], id: string, name: string): Folder[] {
  const cleaned = cleanName(name);
  if (cleaned == null) return [...folders];
  return folders.map((folder) => (folder.id === id ? { ...folder, name: cleaned } : folder));
}

export function deleteFolder(folders: readonly Folder[], id: string): Folder[] {
  return folders.filter((folder) => folder.id !== id);
}

export function moveFolder(folders: readonly Folder[], id: string, offset: -1 | 1): Folder[] {
  const next = [...folders];
  const index = folders.findIndex((folder) => folder.id === id);
  const target = index + offset;
  if (index < 0 || target < 0 || target >= folders.length) return next;
  next[index] = folders[target]!;
  next[target] = folders[index]!;
  return next;
}

export function folderInScope(folder: Folder, projectKeys: ReadonlySet<string>): boolean {
  return folder.projectKeys.some((key) => projectKeys.has(key));
}

export function setAllFoldersCollapsed(
  folders: readonly Folder[],
  collapsed: boolean,
  projectKeys?: ReadonlySet<string>,
): Folder[] {
  return folders.map((folder) => {
    if (folder.collapsed === collapsed || (projectKeys && !folderInScope(folder, projectKeys))) return folder;
    return { ...folder, collapsed };
  });
}

export function setFolderCollapsed(folders: readonly Folder[], id: string, collapsed: boolean): Folder[] {
  return folders.map((folder) => (folder.id === id ? { ...folder, collapsed } : folder));
}

export function toggleFolderCollapsed(folders: readonly Folder[], id: string): Folder[] {
  return folders.map((folder) => (folder.id === id ? { ...folder, collapsed: !folder.collapsed } : folder));
}

export function folderIdForProject(folders: readonly Folder[], key: string): string | null {
  return folders.find((folder) => folder.projectKeys.includes(key))?.id ?? null;
}

export function folderForProject(folders: readonly Folder[], key: string): Folder | undefined {
  return folders.find((folder) => folder.projectKeys.includes(key));
}

function withoutProject(folders: readonly Folder[], key: string): Folder[] {
  return folders.map((folder) =>
    folder.projectKeys.includes(key)
      ? { ...folder, projectKeys: folder.projectKeys.filter((entry) => entry !== key) }
      : folder,
  );
}

/** Put a project in a folder. It leaves any folder that already held it. */
export function moveProjectToFolder(folders: readonly Folder[], key: string, folderId: string): Folder[] {
  const target = folders.find((folder) => folder.id === folderId);
  if (!target || target.projectKeys.includes(key)) return [...folders];
  const cleared = withoutProject(folders, key);
  return cleared.map((folder) =>
    folder.id === folderId ? { ...folder, projectKeys: [...folder.projectKeys, key] } : folder,
  );
}

export function removeProjectFromFolder(folders: readonly Folder[], key: string): Folder[] {
  return withoutProject(folders, key);
}

export function unfiledKeys(folders: readonly Folder[], projectKeys: readonly string[]): string[] {
  const filed = new Set(folders.flatMap((folder) => folder.projectKeys));
  return projectKeys.filter((key) => !filed.has(key));
}

export function keyForProject(environmentId: string, projectId: string): string {
  return projectKey(environmentId, projectId);
}

export function createFolderAndSave(name: string): Folder[] {
  return update((folders) => createFolder(folders, name));
}

export function renameFolderAndSave(id: string, name: string): Folder[] {
  return update((folders) => renameFolder(folders, id, name));
}

export function deleteFolderAndSave(id: string): Folder[] {
  return update((folders) => deleteFolder(folders, id), "Folder deleted");
}

export function moveFolderAndSave(id: string, offset: -1 | 1): Folder[] {
  return update((folders) => moveFolder(folders, id, offset));
}

export function setAllFoldersCollapsedAndSave(collapsed: boolean, projectKeys: ReadonlySet<string>): Folder[] {
  return update((folders) => setAllFoldersCollapsed(folders, collapsed, projectKeys));
}

export function toggleFolderCollapsedAndSave(id: string): Folder[] {
  return update((folders) => toggleFolderCollapsed(folders, id));
}

export function moveProjectToFolderAndSave(key: string, folderId: string): Folder[] {
  return update((folders) => moveProjectToFolder(folders, key, folderId), "Project moved");
}

export function removeProjectFromFolderAndSave(key: string): Folder[] {
  return update((folders) => removeProjectFromFolder(folders, key), "Project moved");
}
