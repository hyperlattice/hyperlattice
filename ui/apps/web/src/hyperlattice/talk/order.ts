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

/** A message as one line of plain text, for lists and notifications. */
export const preview = (text: string) =>
  text
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/[`*_~#>]+/g, "")
    .replace(/\s+/g, " ")
    .trim();

/** "Today", "Yesterday" or a date. */
export function dayOf(at: string, now = new Date()) {
  const date = new Date(at);
  const days = (value: Date) =>
    Math.round(Date.UTC(value.getFullYear(), value.getMonth(), value.getDate()) / 86_400_000);
  const ago = days(now) - days(date);
  if (ago <= 0) return "Today";
  if (ago === 1) return "Yesterday";
  return date.toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    ...(date.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }),
  });
}

export const talkPath = (person: string, thread?: MessageId | null) =>
  `/messages?${new URLSearchParams({ with: person, ...(thread ? { thread } : {}) }).toString()}`;
