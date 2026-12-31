export type PassageAnchor = {
  readonly start: number;
  readonly quote: string;
  readonly before: string;
  readonly after: string;
  readonly competingScore: number;
  readonly version: number;
};

export function parseAnchor(value: unknown): PassageAnchor | null | undefined {
  if (value === null) return null;
  if (!value || typeof value !== "object") return;
  const anchor = value as Partial<PassageAnchor>;
  if (
    typeof anchor.start === "number" && Number.isSafeInteger(anchor.start) && anchor.start >= 0 &&
    typeof anchor.quote === "string" && anchor.quote.trim() &&
    typeof anchor.before === "string" && typeof anchor.after === "string" &&
    typeof anchor.competingScore === "number" && Number.isSafeInteger(anchor.competingScore) &&
    typeof anchor.version === "number" && Number.isSafeInteger(anchor.version)
  ) return anchor as PassageAnchor;
}

// Only trust an exact position in the same revision, even for identical paragraphs.
function version(text: string) {
  let hash = 2166136261;
  for (let i = 0; i < text.length; i++) hash = Math.imul(hash ^ text.charCodeAt(i), 16777619);
  return hash;
}

function contextScore(text: string, start: number, end: number, before: string, after: string) {
  let left = 0;
  let right = 0;
  while (left < before.length && text[start - left - 1] === before.at(-left - 1)) left++;
  while (right < after.length && text[end + right] === after[right]) right++;
  return left + right;
}

export function anchorAt(text: string, start: number, end: number): PassageAnchor {
  const raw = text.slice(start, end);
  const quote = raw.trim();
  start += raw.length - raw.trimStart().length;
  end = start + quote.length;
  const before = text.slice(Math.max(0, start - 80), start);
  const after = text.slice(end, end + 80);
  // After deletion, even a unique remaining copy can share surrounding words.
  let competingScore = -1;
  for (const match of matches(text, quote)) {
    if (match.index === start) continue;
    const score = contextScore(text, match.index, match.index + match[0].length, before, after);
    competingScore = Math.max(competingScore, score);
  }
  return { start, quote, before, after, competingScore, version: version(text) };
}

export function matches(text: string, quote: string) {
  const pattern = quote.trim().replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/\s+/g, "\\s+");
  return text.matchAll(new RegExp(pattern, "g"));
}

export function locatePassage(text: string, passage: string, anchor?: PassageAnchor | null) {
  if (anchor === null || !passage.trim()) return null;
  if (anchor && text.startsWith(anchor.quote, anchor.start) && version(text) === anchor.version) {
    return { start: anchor.start, end: anchor.start + anchor.quote.length };
  }
  let best: { start: number; end: number } | null = null;
  let score = -1;
  for (const match of matches(text, anchor?.quote ?? passage)) {
    const start = match.index;
    const end = start + match[0].length;
    if (!anchor) {
      if (best) return null; // Legacy comments have no way to distinguish duplicates.
      best = { start, end };
      continue;
    }
    const evidence = contextScore(text, start, end, anchor.before, anchor.after);
    // A surviving copy elsewhere must have corroborating context after an edit.
    if (evidence <= anchor.competingScore) continue;
    if (evidence === score) best = null;
    if (evidence > score) {
      score = evidence;
      best = { start, end };
    }
  }
  return best;
}


// Match across simple inline formatting while retaining the original source offsets.
export function previewSpan(source: string, passage: string, ordinal: number, count: number) {
  const find = (text: string) => {
    let selected: { start: number; end: number } | undefined;
    let seen = 0;
    for (const match of matches(text, passage)) {
      if (seen++ === ordinal) selected = { start: match.index, end: match.index + match[0].length };
    }
    return seen === count ? selected : undefined;
  };
  const direct = find(source);
  if (direct) return direct;
  const markers = /[*_`~]|\]\([^()\n]*\)|\[/g;
  const span = find(source.replace(markers, ""));
  if (!span) return;
  for (const match of source.matchAll(markers)) {
    if (match.index >= span.end) break;
    if (match.index <= span.start) span.start += match[0].length;
    span.end += match[0].length;
  }
  return span;
}
