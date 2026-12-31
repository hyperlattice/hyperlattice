/** Links and files found in a thread, so a long conversation can list them in one place. */

import type { ChatAttachment, ChatMessage } from "~/types";

export type ResourceKind = "url" | "file";

export type Resource = {
  readonly kind: ResourceKind;
  readonly value: string;
  readonly attachment?: ChatAttachment;
};

const URL_PATTERN = /https?:\/\/[^\s<>"'`]+/gi;
const FILE_URL_PATTERN = /\bfile:[\\/][^\s<>"'`]+/gi;
const MARKDOWN_LINK_PATTERN = /\[[^\]]*]\(\s*<?([^>\s)]+)>?(?:\s+(?:"[^"]*"|'[^']*'))?\s*\)/g;
const WINDOWS_PATH_PATTERN = /[A-Za-z]:[\\/][^\s<>"'`]+/gi;
const UNIX_PATH_PATTERN =
  /(?<![A-Za-z0-9:/])\/(?:[^\s/<>"'`]+\/)*[^\s/<>"'`]+\.[A-Za-z][A-Za-z0-9]{0,11}/g;
const RELATIVE_PATH_PATTERN =
  /(?:\.{1,2}[\\/])?(?:[\w.-]+[\\/])+[\w.-]+\.[A-Za-z][A-Za-z0-9]{0,11}/g;
const BARE_FILE_PATTERN =
  /\b[\w.-]+\.(?:ts|tsx|js|jsx|mjs|cjs|json|md|mdx|py|rs|go|css|scss|html|htm|yml|yaml|toml|txt|png|jpe?g|gif|webp|svg|pdf|csv|xml|sh|ps1|lock)\b/gi;

const TRAILING_PUNCT = /[),.;:!?\]}>'"]+$/;

/** First appearance wins. Texts are read in order, then attachment names, so newest is last. */
export function extractResources(
  texts: readonly string[],
  attachments: readonly string[] = [],
): Resource[] {
  const found: Resource[] = [];
  const seen = new Set<string>();
  const add = (resource: Resource | null) => {
    if (!resource) return;
    const key = resourceKey(resource);
    if (seen.has(key)) return;
    seen.add(key);
    found.push(resource);
  };

  for (const text of texts) {
    for (const resource of resourcesIn(text)) add(resource);
  }
  for (const attachment of attachments) add(classifyResource(attachment) ?? asFile(attachment));
  return found;
}

// Streaming replaces the edited message. Cache only its matches, never thread order or sources.
type MessageResources = { text: Resource[]; files: Resource[] };
const messageResources = new WeakMap<ChatMessage, MessageResources>();

function resourcesForMessage(message: ChatMessage): MessageResources {
  const cached = messageResources.get(message);
  if (cached) return cached;

  // Upload names are display metadata, even when they look like paths or URLs.
  const files = (message.attachments ?? []).map(
    (attachment): Resource => ({ kind: "file", value: attachment.name, attachment }),
  );
  const matches = { text: resourcesIn(message.text), files };
  messageResources.set(message, matches);
  return matches;
}

/** Record sources chronologically, but keep attachment-only items after text matches. */
export function resourcesWithSources(messages: readonly ChatMessage[]) {
  const sources = new Map<string, ChatMessage>();
  const text = new Map<string, Resource>();
  const files = new Map<string, Resource>();
  const record = (items: Map<string, Resource>, resource: Resource, message: ChatMessage) => {
    const key = resourceKey(resource);
    if (!sources.has(key)) sources.set(key, message);
    items.set(key, resource);
  };
  for (const message of messages) {
    const matches = resourcesForMessage(message);
    for (const resource of matches.text) record(text, resource, message);
    for (const resource of matches.files) record(files, resource, message);
  }
  return { sources, extracted: mergeResources([...text.values()], [...files.values()]) };
}

/** A pasted URL or path. `null` if it is neither. */
export function classifyResource(raw: string): Resource | null {
  const value = raw.trim();
  if (value.length === 0) return null;
  // Avoid URL constructor exceptions for every ordinary path in a pasted list.
  if (/^https?:/i.test(value)) {
    const url = asHttpUrl(trimMatch(value));
    if (url) return { kind: "url", value: url };
  } else if (/^file:/i.test(value)) {
    const fileUrl = asFileUrl(trimMatch(value));
    return fileUrl ? { kind: "file", value: fileUrl } : null;
  }
  if (looksLikeFile(value)) return { kind: "file", value };
  return null;
}

export function resourceKey(resource: Resource): string {
  if (resource.attachment) return `attachment:${resource.attachment.id}`;
  return `${resource.kind}:${resource.value}`;
}

/** Extracted items first, then extras that the thread did not already mention. */
export function mergeResources(
  extracted: readonly Resource[],
  extras: readonly Resource[],
): Resource[] {
  const seen = new Set(extracted.map(resourceKey));
  const merged = [...extracted];
  for (const extra of extras) {
    const key = resourceKey(extra);
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(extra);
  }
  return merged;
}

export function resourceLabel(resource: Resource): string {
  if (resource.attachment) return resource.attachment.name;
  if (resource.kind === "url") return resource.value.replace(/^https?:\/\//i, "");
  const parts = resource.value.split(/[\\/]/);
  return parts[parts.length - 1] || resource.value;
}

function resourcesIn(text: string): Resource[] {
  const occupied: Array<{ start: number; end: number; resource: Resource }> = [];
  const rejectedFileUrls: Array<{ start: number; end: number }> = [];
  const take = (start: number, end: number, resource: Resource | null) => {
    if (!resource) return;
    if (occupied.some((span) => start < span.end && end > span.start)) return;
    occupied.push({ start, end, resource });
  };

  for (const match of text.matchAll(URL_PATTERN)) {
    const raw = match[0];
    const value = asHttpUrl(trimMatch(raw));
    take(match.index, match.index + raw.length, value ? { kind: "url", value } : null);
  }
  for (const match of text.matchAll(FILE_URL_PATTERN)) {
    const raw = match[0];
    const value = asFileUrl(trimMatch(raw));
    if (value) take(match.index, match.index + raw.length, { kind: "file", value });
    // Do not turn part of a rejected URI into a different relative/local filename.
    else rejectedFileUrls.push({ start: match.index, end: match.index + raw.length });
  }
  for (const match of text.matchAll(MARKDOWN_LINK_PATTERN)) {
    const dest = match[1];
    if (dest === undefined) continue;
    const start = match.index + match[0].lastIndexOf(dest);
    take(start, start + dest.length, classifyResource(dest));
  }

  const takeFile = (start: number, raw: string) => {
    const value = trimMatch(raw);
    if (!looksLikeFile(value) || value.includes("://")) return;
    take(start, start + raw.length, { kind: "file", value });
  };

  const pathHits: Array<{ start: number; raw: string }> = [];
  let remaining = mask(text, [...occupied, ...rejectedFileUrls]);
  for (const pattern of [WINDOWS_PATH_PATTERN, UNIX_PATH_PATTERN, RELATIVE_PATH_PATTERN]) {
    for (const match of remaining.matchAll(pattern)) {
      pathHits.push({ start: match.index, raw: match[0] });
    }
  }
  pathHits.sort((a, b) => a.start - b.start);
  for (const hit of pathHits) takeFile(hit.start, hit.raw);
  remaining = mask(text, [...occupied, ...rejectedFileUrls]);
  for (const match of remaining.matchAll(BARE_FILE_PATTERN)) takeFile(match.index, match[0]);

  return occupied.sort((a, b) => a.start - b.start).map((span) => span.resource);
}

function mask(text: string, spans: ReadonlyArray<{ start: number; end: number }>): string {
  if (spans.length === 0) return text;
  const chars = text.split("");
  for (const span of spans) {
    for (let i = span.start; i < span.end && i < chars.length; i++) chars[i] = " ";
  }
  return chars.join("");
}

function asHttpUrl(raw: string): string | null {
  try {
    const url = new URL(raw);
    if (url.protocol !== "http:" && url.protocol !== "https:") return null;
    if (url.host.length === 0) return null;
    return raw;
  } catch {
    return null;
  }
}

function asFileUrl(raw: string): string | null {
  if (!raw.toLowerCase().startsWith("file:")) return null;
  try {
    const url = new URL(raw);
    // A share URI names another host; its path alone would point at the wrong local file.
    // URL normalizes `localhost` to the empty authority. Do not open network paths here.
    if (url.protocol !== "file:" || url.hostname !== "") return null;
    const path = decodeURIComponent(url.pathname);
    if (path.length === 0 || /^[\\/]{2}/.test(path)) return null;
    return path.replace(/^\/([A-Za-z]:)/, "$1");
  } catch {
    return null;
  }
}

function asFile(raw: string): Resource | null {
  const value = raw.trim();
  return value.length === 0 ? null : { kind: "file", value };
}

function looksLikeFile(value: string): boolean {
  if (value.length === 0 || value.length > 512) return false;
  if (/^https?:\/\//i.test(value) || value.includes("://")) return false;
  if (/[<>"|?*\n\r]/.test(value)) return false;
  if (/^[A-Za-z]:[\\/]/.test(value)) return true;
  if (value.startsWith("/") || value.startsWith("./") || value.startsWith("../")) return true;
  if (value.includes("/") || value.includes("\\")) return /\.[A-Za-z][A-Za-z0-9]{0,11}$/.test(value);
  return /\.[A-Za-z][A-Za-z0-9]{0,11}$/.test(value);
}

function trimMatch(raw: string): string {
  let value = raw.trim();
  while (value.length > 0 && TRAILING_PUNCT.test(value)) {
    if (value.endsWith(")") && balancedParens(value)) break;
    value = value.slice(0, -1);
  }
  return value;
}

function balancedParens(value: string): boolean {
  let depth = 0;
  for (const char of value) {
    if (char === "(") depth++;
    else if (char === ")") depth--;
    if (depth < 0) return false;
  }
  return depth === 0;
}
