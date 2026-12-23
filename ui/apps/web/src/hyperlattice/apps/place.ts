/** A part of the window, in pixels of the screen. */
export type Area = { x: number; y: number; width: number; height: number };

/**
 * What opens on top of the interface. An app's page is above all of it, so the page has to make
 * room. Tooltips and notices are left out: they come by themselves, and hiding the page for them
 * would interrupt whoever types in it.
 */
const ABOVE = [
  "[role=dialog]",
  "[role=alertdialog]",
  "[role=menu]",
  "[role=listbox]",
  "[data-slot$=-backdrop]",
  "[data-slot$=-popup]",
].join();
const PASSING = "[data-slot=tooltip-popup], [data-slot^=toast]";

/** How long something may still move after it changed, such as a menu that opens. */
const SETTLE = 500;

const empty = ({ width, height }: DOMRect) => width < 1 || height < 1;

export const overlaps = (a: DOMRect, b: DOMRect) =>
  !empty(a) &&
  !empty(b) &&
  a.left < b.right &&
  b.left < a.right &&
  a.top < b.bottom &&
  b.top < a.bottom;

/** Where the page belongs now. `null` while there is no room, or something is on top. */
export function areaOf(slot: HTMLElement): Area | null {
  const rect = slot.getBoundingClientRect();
  if (empty(rect)) return null;
  for (const element of slot.ownerDocument.querySelectorAll(ABOVE)) {
    if (element.contains(slot) || slot.contains(element) || element.closest(PASSING)) continue;
    if (overlaps(element.getBoundingClientRect(), rect)) return null;
  }
  const scale = window.devicePixelRatio;
  return {
    x: rect.x * scale,
    y: rect.y * scale,
    width: rect.width * scale,
    height: rect.height * scale,
  };
}

/** Says where the page belongs, now and whenever that changes. Hides it when this stops. */
export function keepPlaced(slot: HTMLElement, place: (area: Area | null) => void) {
  let last: string | undefined;
  let until = 0;
  let frame = 0;
  const measure = () => {
    const area = areaOf(slot);
    const next = JSON.stringify(area);
    if (next !== last) {
      last = next;
      place(area);
    }
  };
  const step = () => {
    measure();
    frame = performance.now() < until ? requestAnimationFrame(step) : 0;
  };
  const watch = () => {
    until = performance.now() + SETTLE;
    if (frame === 0) frame = requestAnimationFrame(step);
  };
  const sizes = new ResizeObserver(watch);
  sizes.observe(slot);
  const changes = new MutationObserver(watch);
  changes.observe(slot.ownerDocument.body, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["hidden", "data-open", "data-closed"],
  });
  window.addEventListener("resize", watch);
  measure();
  watch();
  return () => {
    sizes.disconnect();
    changes.disconnect();
    window.removeEventListener("resize", watch);
    cancelAnimationFrame(frame);
    place(null);
  };
}
