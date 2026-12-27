import { sameJson } from "../sameJson";
import type { Message, MessageId } from "./talks";

/** Someone who writes again soon after gets no new heading. */
const TOGETHER = 5 * 60_000;

export type Entry = {
  message: Message;
  replies: Message[];
  /** Shows who wrote it. */
  heads: boolean;
};

/** Puts replies under their messages, and messages by the same person together. */
export function entriesOf(messages: readonly Message[], newFrom: MessageId | null): Entry[] {
  const entries: Entry[] = [];
  const byId = new Map<MessageId, Entry>();
  for (const message of messages) {
    const root = message.reply_to === null ? undefined : byId.get(message.reply_to);
    if (root) {
      root.replies.push(message);
      continue;
    }
    const entry = {
      message,
      replies: [],
      heads: headed(entries.at(-1)?.message, message, newFrom),
    };
    entries.push(entry);
    byId.set(message.id, entry);
  }
  return entries;
}

export const headed = (
  before: Message | undefined,
  { id, mine, at }: Message,
  newFrom: MessageId | null,
) =>
  before === undefined ||
  before.mine !== mine ||
  id === newFrom ||
  Date.parse(at) - Date.parse(before.at) > TOGETHER ||
  new Date(at).toDateString() !== new Date(before.at).toDateString();

/**
 * Every change to any conversation loads the open one again. What stayed the same in it keeps its
 * identity, so that only new and changed messages render.
 */
export function keepUnchanged<
  Page extends { readonly messages: readonly { readonly id: string }[]; readonly more: boolean },
>(before: Page | null, after: Page): Page {
  if (before === null) return after;
  // Most refreshes keep the same order. Index by ID only when the page shifts.
  let known: Map<string, Page["messages"][number]> | undefined;
  const messages = after.messages.map((message, index) => {
    let old = before.messages[index];
    if (old?.id !== message.id) {
      known ??= new Map(before.messages.map((item) => [item.id, item]));
      old = known.get(message.id);
    }
    return old && sameJson(old, message) ? old : message;
  });
  const same =
    before.more === after.more &&
    before.messages.length === messages.length &&
    messages.every((message, index) => message === before.messages[index]);
  return same ? before : { ...after, messages };
}

/** A message as one line of plain text, for lists and notifications. */
export const preview = (text: string) =>
  text
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/[`*_~#>]+/g, "")
    .replace(/\s+/g, " ")
    .trim();

// Cache the two formats. The calendar day comes from the current local zone on every render.
const monthDay = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  timeZone: "UTC",
});
const yearMonthDay = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "short",
  day: "numeric",
  timeZone: "UTC",
});
const localDay = (date: Date) => Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());

/** "Today", "Yesterday" or a date. */
export function dayOf(at: string, now = new Date()) {
  const date = new Date(at);
  const day = localDay(date);
  if (!Number.isFinite(day)) return date.toString();
  const ago = (localDay(now) - day) / 86_400_000;
  if (ago <= 0) return "Today";
  if (ago === 1) return "Yesterday";
  return (date.getFullYear() === now.getFullYear() ? monthDay : yearMonthDay).format(day);
}

export const talkPath = (person: string, thread?: MessageId | null) =>
  `/messages?${new URLSearchParams({ with: person, ...(thread ? { thread } : {}) }).toString()}`;
