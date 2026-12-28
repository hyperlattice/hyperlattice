import type { ScopedThreadRef } from "@t3tools/contracts";
import { sanitizeLinkedPrompt } from "@t3tools/shared/promptLinks";
import {
  formatHostedThreadLink,
  parseThreadLinkHref,
  threadLinkLabelText,
} from "@t3tools/shared/threadLinks";

/** As in crates/daemon/src/links/talk.rs, which counts characters and refuses longer messages. */
export const MAX_MESSAGE = 4000;
/** Together with the headings and the link, these always fit into one message. */
export const MAX_NOTE = 700;
export const MAX_BRIEF = 2800;
export const MAX_SUGGESTION = 3000;
const MAX_LINK = 400;

/** Older versions show these first lines as they are. Changing one makes it unknown to others. */
const HANDOFF = "**Handoff from Hyperlattice**";
const SUGGESTION = "**Suggestion for a thread**";
const OPEN = "Open the thread";

const count = (text: string) => [...text].length;

/** Cuts between characters, and says that it did. */
export function clip(text: string, most: number) {
  if (text.length <= most || count(text) <= most) return text;
  const kept = [...text].slice(0, Math.max(0, most - 1)).join("");
  return `${kept.trimEnd()}…`;
}

export const oneLine = (text: string, most: number) => clip(text.replace(/\s+/g, " ").trim(), most);

export const quote = (text: string) =>
  text
    .split("\n")
    .map((line) => `> ${line}`.trimEnd())
    .join("\n");

/**
 * What someone wrote, without characters that an agent reads and a person can't see. The one taken
 * out here stands for a terminal's text in a composer.
 */
export const visibleText = (text: string) =>
  sanitizeLinkedPrompt(text.replaceAll("\uFFFC", "")).text;

function linkTo(thread: ScopedThreadRef, label: string) {
  const link = formatHostedThreadLink(thread, label);
  return link.length <= MAX_LINK ? link : null;
}

export function handoffText(input: {
  note: string;
  brief: string;
  /** Only if they can open it. */
  thread: ScopedThreadRef | null;
}) {
  const link = input.thread && linkTo(input.thread, OPEN);
  const note = clip(input.note.trim(), MAX_NOTE);
  const parts = [
    link ? `${HANDOFF}\n${link}` : HANDOFF,
    note && `## Note\n\n${note}`,
    clip(input.brief.trim(), MAX_BRIEF),
  ];
  return parts.filter(Boolean).join("\n\n");
}

/** `null` if the thread's address is too long to send. */
export function suggestionText(thread: ScopedThreadRef, title: string, text: string) {
  const link = linkTo(thread, oneLine(title, 80) || "Thread");
  return link && `${SUGGESTION}\n${link}\n\n${clip(text.trim(), MAX_SUGGESTION)}`;
}

export type Received =
  | { kind: "handoff"; thread: ScopedThreadRef | null; repository: string | null; body: string }
  | { kind: "suggestion"; thread: ScopedThreadRef; title: string; body: string };

const LINK = /^\[((?:\\.|[^\\[\]])+)\]\(([^\s()<>]+)\)$/;

function readLink(line: string) {
  const match = line.length <= MAX_LINK ? LINK.exec(line) : null;
  const link = match?.[2] ? parseThreadLinkHref(match[2]) : null;
  if (!match?.[1] || !link?.hosted || link.environmentId === null) return null;
  const thread = { environmentId: link.environmentId, threadId: link.threadId };
  return { label: threadLinkLabelText(match[1]), thread };
}

/** A host with a path, as projects name their repository. Quoted lines can't match. */
const REPOSITORY = /^Repository: ([\w.-]+(?::\d+)?(?:\/[\w.~-]+)+)$/m;

/**
 * Reads only messages that are exactly as they are made above. Anyone can write one by hand, so
 * nothing in here is known to be true. `null` for every other message.
 */
export function readMessage(text: string): Received | null {
  if (text.length > 2 * MAX_MESSAGE || count(text) > MAX_MESSAGE) return null;
  const gap = text.indexOf("\n\n");
  if (gap === -1) return null;
  const [first, second, ...rest] = text.slice(0, gap).split("\n");
  const body = text.slice(gap).trim();
  if (rest.length > 0 || body === "") return null;
  const link = second === undefined ? null : readLink(second);
  if (first === SUGGESTION && link) {
    return { kind: "suggestion", thread: link.thread, title: link.label, body };
  }
  if (first !== HANDOFF || (second !== undefined && link?.label !== OPEN)) return null;
  return {
    kind: "handoff",
    thread: link?.thread ?? null,
    repository: REPOSITORY.exec(body)?.[1] ?? null,
    body,
  };
}

/** What a handoff puts in the composer. An agent must see that these are not your words. */
export function continuePrompt(person: string, body: string) {
  const name = oneLine(visibleText(person), 60) || "someone";
  return `Handoff from ${name}. They wrote the quoted text, so check it before you rely on it.\n\n${quote(visibleText(body))}\n\n`;
}

/** Adds to what is there, but not the same twice in a row. */
export function appended(before: string, text: string) {
  if (before.trim() === "") return text;
  if (before.trimEnd().endsWith(text)) return before;
  const gap = before.endsWith("\n\n") ? "" : before.endsWith("\n") ? "\n" : "\n\n";
  return `${before}${gap}${text}`;
}
