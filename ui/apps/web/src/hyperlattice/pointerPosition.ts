import type { LivePoint } from "@t3tools/contracts";

export const COMPOSER = "[data-chat-composer-stack]";
const ROW = "[data-timeline-row-id]";
const TEXT = "[data-thread-find-text]";
export type Position = { x: number; y: number };
export const fraction = (n: number) => Math.max(0, Math.min(1, n));

// Cache text offsets only. Geometry changes with wrapping and scrolling, even without DOM edits.
type TextIndex = {
  nodes: Text[];
  starts: Map<Node, number>;
  ends: number[];
  length: number;
  observer: MutationObserver;
};
const indexes = new WeakMap<Element, TextIndex>();

function indexText(body: Element): TextIndex {
  const cached = indexes.get(body);
  // A synchronous lookup can precede delivery of MutationObserver callbacks.
  if (cached && !cached.observer.takeRecords().length) return cached;
  cached?.observer.disconnect();
  const observer = new MutationObserver(() => {
    observer.disconnect();
    indexes.delete(body);
  });
  const nodes: Text[] = [];
  const starts = new Map<Node, number>();
  const ends: number[] = [];
  let length = 0;
  const walker = body.ownerDocument.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    starts.set(node, length);
    nodes.push(node as Text);
    length += (node as Text).length;
    ends.push(length);
  }
  observer.observe(body, { childList: true, characterData: true, subtree: true });
  const index = { nodes, starts, ends, length, observer };
  indexes.set(body, index);
  return index;
}

/** Do not snap a pointer over blank space to the nearest paragraph. */
function characterAt(body: Element, x: number, y: number): LivePoint["text"] {
  const doc = body.ownerDocument;
  const caret = doc.caretPositionFromPoint?.(x, y);
  const fallback = caret ? null : doc.caretRangeFromPoint?.(x, y);
  const node = caret?.offsetNode ?? fallback?.startContainer;
  if (!node || node.nodeType !== Node.TEXT_NODE || !body.contains(node)) return;
  const range = doc.createRange();
  range.setStart(node, caret?.offset ?? fallback?.startOffset ?? 0);
  range.collapse(true);
  const box = range.getBoundingClientRect();
  if (!box.height || y < box.top || y > box.bottom || Math.abs(x - box.left) > 10) return;

  // Only the offset and length of already rendered message text go on the wire.
  const { starts, length } = indexText(body);
  const start = starts.get(node);
  if (start !== undefined && length <= 10_000_000)
    return { offset: start + range.startOffset, length };
}

function locateCharacter(body: Element, text: NonNullable<LivePoint["text"]>): Position | null {
  const doc = body.ownerDocument;
  const { nodes, ends, length } = indexText(body);
  if (length !== text.length || text.offset > length) return null;
  let low = 0;
  let high = ends.length;
  while (low < high) {
    const mid = (low + high) >>> 1;
    if (ends[mid]! < text.offset) low = mid + 1;
    else high = mid;
  }
  const node = nodes[low];
  if (!node) return null;
  const range = doc.createRange();
  range.setStart(node, text.offset - (ends[low - 1] ?? 0));
  range.collapse(true);
  const box = range.getBoundingClientRect();
  if (!box.height) return null;
  return { x: box.left, y: box.top + box.height / 2 };
}

function relative(element: Element, anchor: string, x: number, y: number): LivePoint | null {
  const box = element.getBoundingClientRect();
  if (!box.width || !box.height || anchor.length > 300) return null;
  return {
    anchor,
    x: fraction((x - box.left) / box.width),
    y: fraction((y - box.top) / box.height),
  };
}

function onRow(row: HTMLElement, x: number, y: number): LivePoint | null {
  const point = relative(row, "row:" + row.dataset.timelineRowId, x, y);
  if (!point) return null;
  const body = row.querySelector(TEXT);
  const text = body && characterAt(body, x, y);
  return text ? { ...point, text } : point;
}

/** Ignore everything outside the shared surfaces. A composer never contributes text anchors. */
export function pointerAt(
  column: HTMLElement,
  scroll: HTMLElement | undefined,
  x: number,
  y: number,
): LivePoint | null {
  const target = column.ownerDocument.elementFromPoint(x, y);
  if (!target || target.closest("[data-chat-column]") !== column) return null;
  const composer = target.closest(COMPOSER);
  if (composer) return relative(composer, "composer", x, y);
  if (!scroll?.contains(target)) return null;
  const row = target.closest<HTMLElement>(ROW);
  return row ? onRow(row, x, y) : relative(scroll, "timeline", x, y);
}

/** Track a line just below the viewport's top, or the live end regardless of window height. */
export const SCROLL_INSET = 18;

export function scrollAt(scroll: HTMLElement): LivePoint {
  const max = scroll.scrollHeight - scroll.clientHeight;
  if (max - scroll.scrollTop <= 1) return { anchor: "end", x: 0, y: 1 };
  if (scroll.scrollTop <= 1) return { anchor: "start", x: 0, y: 0 };
  const box = scroll.getBoundingClientRect();
  const x = box.left + box.width / 2;
  const y = box.top + SCROLL_INSET;
  const row = scroll.ownerDocument.elementFromPoint(x, y)?.closest<HTMLElement>(ROW);
  if (row && scroll.contains(row)) {
    const point = onRow(row, x, y);
    if (point) return point;
  }
  return { anchor: "progress", x: 0, y: fraction(scroll.scrollTop / max) };
}

export function locate(element: Element, at: LivePoint): Position | null {
  const box = element.getBoundingClientRect();
  if (!box.width || !box.height) return null;
  if (at.anchor.startsWith("row:") && at.text) {
    const body = element.querySelector(TEXT);
    const char = body && locateCharacter(body, at.text);
    if (
      char &&
      char.x >= box.left &&
      char.x <= box.right &&
      char.y >= box.top &&
      char.y <= box.bottom
    )
      return char;
  }
  return { x: box.left + box.width * fraction(at.x), y: box.top + box.height * fraction(at.y) };
}
