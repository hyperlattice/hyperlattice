import {
  resolveThreadRequest,
  type ThreadListStatusInput,
} from "@t3tools/client-runtime/state/thread-status";

import { readJson, threadKey, writeJson } from "../persist";

/** Local store for pinned bots. */
export const BOTS_KEY = "hyperlattice:bots:v1";

export const BOT_SHAPES = ["circle", "square", "diamond", "hex", "drop"] as const;
export type BotShape = (typeof BOT_SHAPES)[number];

/** A simple emoji, or a generated identicon-like color and shape. */
export type BotFace = { emoji: string } | { hue: number; shape: BotShape };

/** A long-lived thread with a face and a fixed sidebar spot. */
export type Bot = {
  threadKey: string;
  name: string;
  customName?: string;
  face: BotFace;
};

export type BotDetails = {
  name?: string;
  face?: BotFace;
};

const listeners = new Set<() => void>();
let watching = false;
let cachedRaw: string | undefined;
let cached: Bot[] = [];

/** Canonical idea key: `environmentId/threadId`. */
export function botThreadKey(environmentId: string, threadId: string): string {
  return threadKey(environmentId, threadId);
}

/** Reads `environmentId/threadId`, and the sidebar's `environmentId:threadId`. */
export function parseBotThreadKey(
  key: string,
): { environmentId: string; threadId: string } | null {
  const slash = key.indexOf("/");
  if (slash > 0 && slash < key.length - 1) {
    return { environmentId: key.slice(0, slash), threadId: key.slice(slash + 1) };
  }
  const colon = key.indexOf(":");
  if (colon > 0 && colon < key.length - 1) {
    return { environmentId: key.slice(0, colon), threadId: key.slice(colon + 1) };
  }
  return null;
}

function canonicalKey(key: string): string {
  const parsed = parseBotThreadKey(key);
  return parsed ? botThreadKey(parsed.environmentId, parsed.threadId) : key.trim();
}

function hashOf(value: string): number {
  let hash = 0x811c9dc5;
  for (const char of value) {
    hash = Math.imul(hash ^ (char.codePointAt(0) ?? 0), 0x01000193);
  }
  return (hash ^ (hash >>> 13)) >>> 0;
}

/** Same thread always gets the same generated face. */
export function faceOf(key: string): BotFace {
  const hash = hashOf(canonicalKey(key) || key);
  return {
    hue: hash % 360,
    shape: BOT_SHAPES[hash % BOT_SHAPES.length] ?? "circle",
  };
}

function isShape(value: unknown): value is BotShape {
  return typeof value === "string" && (BOT_SHAPES as readonly string[]).includes(value);
}

function parseFace(value: unknown, key: string): BotFace {
  if (typeof value === "string" && value.trim()) return { emoji: value.trim() };
  if (value && typeof value === "object") {
    const face = value as { emoji?: unknown; hue?: unknown; shape?: unknown };
    if (typeof face.emoji === "string" && face.emoji.trim()) return { emoji: face.emoji.trim() };
    if (typeof face.hue === "number" && Number.isFinite(face.hue) && isShape(face.shape)) {
      return { hue: ((face.hue % 360) + 360) % 360, shape: face.shape };
    }
  }
  return faceOf(key);
}

function parseBot(value: unknown): Bot | null {
  if (!value || typeof value !== "object") return null;
  const entry = value as { threadKey?: unknown; name?: unknown; face?: unknown };
  if (typeof entry.threadKey !== "string" || !entry.threadKey.trim()) return null;
  const key = canonicalKey(entry.threadKey);
  if (!parseBotThreadKey(key)) return null;
  const name = typeof entry.name === "string" && entry.name.trim() ? entry.name.trim() : "Bot";
  const bot: Bot = { threadKey: key, name, face: parseFace(entry.face, key) };
  if ("customName" in entry && typeof entry.customName === "string" && entry.customName.trim()) {
    bot.customName = entry.customName.trim();
  }
  return bot;
}

function parseBots(value: unknown): Bot[] | null {
  if (!Array.isArray(value)) return null;
  const seen = new Set<string>();
  const bots: Bot[] = [];
  for (const entry of value) {
    const bot = parseBot(entry);
    if (!bot || seen.has(bot.threadKey)) continue;
    seen.add(bot.threadKey);
    bots.push(bot);
  }
  return bots;
}

function rawStore(): string | null {
  try {
    return localStorage.getItem(BOTS_KEY);
  } catch {
    return null;
  }
}

function readBots(): Bot[] {
  const raw = rawStore();
  const token = raw ?? "";
  if (cachedRaw !== token) {
    cachedRaw = token;
    cached = readJson(BOTS_KEY, [], parseBots);
  }
  return cached;
}

function writeBots(bots: readonly Bot[]): void {
  cached = [...bots];
  writeJson(BOTS_KEY, cached);
  // Keep the session copy even if storage rejected the write.
  cachedRaw = rawStore() ?? "";
  for (const listener of listeners) listener();
}

function watchStorage() {
  if (watching || typeof window === "undefined") return;
  watching = true;
  window.addEventListener("storage", (event) => {
    if (event.key === BOTS_KEY || event.key === null) {
      cachedRaw = undefined;
      for (const listener of listeners) listener();
    }
  });
}

/** Pinned bots, in the order they keep in the sidebar. */
export function listBots(): Bot[] {
  return readBots();
}

export function botOf(key: string): Bot | null {
  const canonical = canonicalKey(key);
  return readBots().find((bot) => bot.threadKey === canonical) ?? null;
}

export function isBot(key: string): boolean {
  return botOf(key) !== null;
}

/**
 * Gives a thread a face and a fixed spot. Pinning again keeps that spot and
 * updates the name or face when those are given.
 */
export function pinBot(key: string, details: BotDetails = {}): Bot | null {
  const thread = canonicalKey(key);
  if (!parseBotThreadKey(thread)) return null;
  const bots = [...readBots()];
  const index = bots.findIndex((bot) => bot.threadKey === thread);
  const current = index >= 0 ? bots[index] : undefined;
  const name = details.name?.trim() || current?.name || "Bot";
  const face = details.face ?? current?.face ?? faceOf(thread);
  const bot: Bot = { ...current, threadKey: thread, name, face };
  if (current) bots[index] = bot;
  else bots.push(bot);
  writeBots(bots);
  return bot;
}

/** An empty nickname restores the live thread title. */
export function renameBot(key: string, name: string, face?: BotFace): void {
  const current = botOf(key);
  const customName = name.trim();
  if (!current) return;
  const next = { ...current, face: face ?? current.face };
  if ((current.customName ?? "") === customName && next.face === current.face) return;
  if (customName) next.customName = customName;
  else delete next.customName;
  writeBots(readBots().map((bot) => (bot === current ? next : bot)));
}

export function moveBot(
  key: string,
  direction: "first" | "left" | "right" | { over: string },
  visibleKeys?: readonly string[],
): void {
  const saved = readBots();
  const visible = visibleKeys && new Set(visibleKeys);
  const bots = visible ? saved.filter((bot) => visible.has(bot.threadKey)) : [...saved];
  const thread = canonicalKey(key);
  const index = bots.findIndex((bot) => bot.threadKey === thread);
  const bot = bots[index];
  if (!bot) return;
  const target =
    typeof direction === "object"
      ? bots.findIndex((item) => item.threadKey === direction.over)
      : direction === "first"
        ? 0
        : index + (direction === "left" ? -1 : 1);
  if (target === index || target < 0 || target >= bots.length) return;
  bots.splice(index, 1);
  bots.splice(target, 0, bot);
  if (!visible) return writeBots(bots);
  // Fill only visible slots, preserving hidden pins at their original indices.
  let next = 0;
  writeBots(saved.map((item) => (visible.has(item.threadKey) ? (bots[next++] ?? item) : item)));
}

export function unpinBot(key: string): boolean {
  const thread = canonicalKey(key);
  if (!thread) return false;
  const bots = readBots();
  const next = bots.filter((bot) => bot.threadKey !== thread);
  if (next.length === bots.length) return false;
  writeBots(next);
  return true;
}

export function subscribeBots(listener: () => void): () => void {
  watchStorage();
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

type NeedsYouInput = Partial<ThreadListStatusInput> & {
  hasPendingApprovals?: boolean;
  hasPendingUserInput?: boolean;
};

/** Whether the thread is waiting for input, approval, or another request. */
export function botNeedsYou(thread: NeedsYouInput | null | undefined): boolean {
  if (!thread) return false;
  if (thread.hasPendingApprovals || thread.hasPendingUserInput) return true;
  return (
    resolveThreadRequest({
      hasPendingApprovals: Boolean(thread.hasPendingApprovals),
      hasPendingUserInput: Boolean(thread.hasPendingUserInput),
      pendingSubagentRequest: thread.pendingSubagentRequest ?? null,
      pendingGuestMessageCount: thread.pendingGuestMessageCount ?? 0,
      runtime: thread.runtime ?? null,
      blockedOnThreadWait: thread.blockedOnThreadWait === true,
      connectionPhase: thread.connectionPhase ?? "connected",
      remoteWorking: thread.remoteWorking === true,
      ...(thread.pendingBackgroundTasks
        ? { pendingBackgroundTasks: thread.pendingBackgroundTasks }
        : {}),
      ...(thread.source ? { source: thread.source } : {}),
    }) !== null
  );
}

/** Whole percent from 0 to 100, or `null` when the parent gave none. */
export function botProgress(value: number | undefined): number | null {
  if (value == null || !Number.isFinite(value)) return null;
  return Math.max(0, Math.min(100, Math.round(value)));
}
