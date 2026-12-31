/** Markdown Studio comments and in-document search. */
import { parseAnchor, type PassageAnchor } from "./passages";

// Legacy callers can still recover v1 comments. Their environment is unknown.
export const STUDIO_STORAGE_KEY = "hyperlattice:studio:v1";

export function studioStorageKey(environmentId: string, cwd: string, relativePath: string) {
  return `hyperlattice:studio:v2:${JSON.stringify([environmentId, cwd, relativePath])}`;
}

export type StudioReplyAuthor = "user" | "agent";

export type StudioReply = {
  readonly id: string;
  readonly body: string;
  readonly author: StudioReplyAuthor;
  readonly createdAt: number;
};

export type StudioComment = {
  readonly id: string;
  readonly path: string;
  readonly passage: string;
  readonly anchor?: PassageAnchor | null | undefined;
  readonly body: string;
  readonly createdAt: number;
  readonly resolved: boolean;
  readonly replies: readonly StudioReply[];
};

export type StudioSearchHit = {
  readonly start: number;
  readonly end: number;
};

type StudioStore = {
  readonly comments: readonly StudioComment[];
};

const EMPTY_STORE: StudioStore = { comments: [] };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function parseReply(value: unknown): StudioReply | null {
  if (!isRecord(value)) return null;
  if (typeof value.id !== "string" || value.id.length === 0) return null;
  if (typeof value.body !== "string") return null;
  if (value.author !== "user" && value.author !== "agent") return null;
  if (typeof value.createdAt !== "number" || !Number.isFinite(value.createdAt)) return null;
  return {
    id: value.id,
    body: value.body,
    author: value.author,
    createdAt: value.createdAt,
  };
}

function parseComment(value: unknown): StudioComment | null {
  if (!isRecord(value)) return null;
  if (typeof value.id !== "string" || value.id.length === 0) return null;
  if (typeof value.path !== "string" || value.path.length === 0) return null;
  if (typeof value.passage !== "string" || value.passage.length === 0) return null;
  if (typeof value.body !== "string") return null;
  if (typeof value.createdAt !== "number" || !Number.isFinite(value.createdAt)) return null;
  if (typeof value.resolved !== "boolean") return null;
  if (!Array.isArray(value.replies)) return null;
  const replies: StudioReply[] = [];
  for (const reply of value.replies) {
    const parsed = parseReply(reply);
    if (parsed === null) return null;
    replies.push(parsed);
  }
  return {
    id: value.id,
    path: value.path,
    passage: value.passage,
    anchor: parseAnchor(value.anchor),
    body: value.body,
    createdAt: value.createdAt,
    resolved: value.resolved,
    replies,
  };
}

function parseStore(value: unknown): StudioStore | null {
  if (!isRecord(value) || !Array.isArray(value.comments)) return null;
  const comments: StudioComment[] = [];
  for (const comment of value.comments) {
    const parsed = parseComment(comment);
    if (parsed === null) return null;
    comments.push(parsed);
  }
  return { comments };
}

function readStore(storageKey: string): StudioStore | null {
  // Only a missing key is safe to initialize. Never replace unreadable data.
  try {
    const raw = localStorage.getItem(storageKey);
    return raw === null ? EMPTY_STORE : parseStore(JSON.parse(raw));
  } catch {
    return null;
  }
}

function saveStore(storageKey: string, comments: readonly StudioComment[]): boolean {
  try {
    const next = JSON.stringify({ comments });
    localStorage.setItem(storageKey, next);
    return localStorage.getItem(storageKey) === next;
  } catch {
    return false;
  }
}

function newId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `studio-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function normalizePassage(passage: string): string {
  return passage.replace(/\s+/g, " ").trim();
}

/** Human-readable file path. Storage identity also includes the environment. */
export function studioPath(cwd: string, relativePath: string): string {
  const root = cwd.replaceAll("\\", "/").replace(/\/+$/, "");
  const relative = relativePath.replaceAll("\\", "/").replace(/^\/+/, "");
  return root.length === 0 ? relative : `${root}/${relative}`;
}

export function commentKey(path: string, passage: string): string {
  return `${path}\0${normalizePassage(passage)}`;
}

export function addComment(
  input: {
    readonly path: string;
    readonly passage: string;
    readonly anchor?: PassageAnchor | null | undefined;
    readonly body: string;
  },
  storageKey = STUDIO_STORAGE_KEY,
): StudioComment | null {
  const path = input.path.trim();
  const passage = normalizePassage(input.passage);
  const body = input.body.trim();
  if (path.length === 0 || passage.length === 0 || body.length === 0) return null;
  const comment: StudioComment = {
    id: newId(),
    path,
    passage,
    anchor: input.anchor,
    body,
    createdAt: Date.now(),
    resolved: false,
    replies: [],
  };
  const store = readStore(storageKey);
  return store && saveStore(storageKey, [...store.comments, comment]) ? comment : null;
}

export function listComments(
  path: string,
  passage?: string,
  storageKey = STUDIO_STORAGE_KEY,
): StudioComment[] {
  const file = path.trim();
  if (file.length === 0) return [];
  const wanted = passage === undefined ? null : normalizePassage(passage);
  return (readStore(storageKey)?.comments ?? []).filter((comment) => {
    if (comment.path !== file) return false;
    if (wanted === null) return true;
    return comment.passage === wanted;
  });
}

function pendingLegacyComments(legacy: readonly StudioComment[], existing: readonly StudioComment[]) {
  const ids = new Set(existing.map((comment) => comment.id));
  return legacy.filter(({ id }) => {
    if (ids.has(id)) return false;
    ids.add(id);
    return true;
  });
}

export function legacyCommentCount(path: string, existing: readonly StudioComment[]) {
  return pendingLegacyComments(listComments(path), existing).length;
}

export function importLegacyComments(path: string, storageKey: string): number | null {
  if (storageKey === STUDIO_STORAGE_KEY) return null;
  const store = readStore(storageKey);
  const legacy = readStore(STUDIO_STORAGE_KEY);
  if (!store || !legacy || legacy === EMPTY_STORE) return null;
  const file = path.trim();
  const pending = pendingLegacyComments(
    legacy.comments.filter((comment) => comment.path === file),
    store.comments,
  );
  if (!pending.length) return 0;
  return saveStore(storageKey, [...store.comments, ...pending]) ? pending.length : null;
}

function updateComment(
  storageKey: string,
  id: string,
  update: (current: StudioComment) => StudioComment | null,
): StudioComment | null {
  const store = readStore(storageKey);
  const current = store?.comments.find((comment) => comment.id === id);
  if (!store || !current) return null;
  const next = update(current);
  if (!next) return null;
  const comments = store.comments.map((comment) => (comment === current ? next : comment));
  return saveStore(storageKey, comments) ? next : null;
}

export function editComment(
  id: string,
  body: string,
  expectedBody: string,
  storageKey = STUDIO_STORAGE_KEY,
): StudioComment | null {
  const text = body.trim();
  if (!text) return null;
  return updateComment(storageKey, id, (comment) =>
    comment.body === expectedBody ? { ...comment, body: text } : null,
  );
}

export function resolveComment(
  id: string,
  resolved = true,
  storageKey = STUDIO_STORAGE_KEY,
): StudioComment | null {
  return updateComment(storageKey, id, (comment) => ({ ...comment, resolved }));
}

export function addReply(
  commentId: string,
  body: string,
  author: StudioReplyAuthor = "user",
  storageKey = STUDIO_STORAGE_KEY,
): StudioComment | null {
  const text = body.trim();
  if (text.length === 0) return null;
  return updateComment(storageKey, commentId, (comment) => ({
    ...comment,
    replies: [...comment.replies, { id: newId(), body: text, author, createdAt: Date.now() }],
  }));
}

export function studioPattern(needle: string) {
  return new RegExp(needle.replace(/[.*+?^{}$()|[\]\\]/g, "\\$&"), "giu");
}

/** Keep only UTF-16 starts in the editor, even for millions of literal matches. */
export function studioMatchStarts(text: string, needle: string): number[] {
  const starts: number[] = [];
  if (!needle || !text) return starts;
  const pattern = studioPattern(needle);
  // Unicode simple case folding preserves the width of each literal match.
  while (pattern.test(text)) starts.push(pattern.lastIndex - needle.length);
  return starts;
}

/** Case-insensitive, non-overlapping matches in document order. */
export function searchStudioText(text: string, query: string): StudioSearchHit[] {
  const needle = query.trim();
  return studioMatchStarts(text, needle).map((start) => ({ start, end: start + needle.length }));
}

export function askAgentPrompt(input: {
  readonly path: string;
  readonly passage: string;
  readonly comment: string;
}): string {
  return [
    `Please reply to this comment on ${input.path}.`,
    "",
    "Passage:",
    input.passage.trim(),
    "",
    "Comment:",
    input.comment.trim(),
  ].join("\n");
}

export function mermaidBlocks(text: string): string[] {
  const blocks: string[] = [];
  const fence = /```mermaid[^\n]*\n([\s\S]*?)```/gi;
  let match = fence.exec(text);
  while (match) {
    blocks.push(match[1] ?? "");
    match = fence.exec(text);
  }
  return blocks;
}
