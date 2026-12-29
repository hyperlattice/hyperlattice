import type { LegendListRef } from "@legendapp/list/react";
import type { LivePoint } from "@t3tools/contracts";
import type { TimelineViewport } from "../components/chat/timelineViewport";
import { fraction, locate, type Position, SCROLL_INSET } from "./pointerPosition";

export type LiveTimeline = { viewport: TimelineViewport; list: LegendListRef };
const mounted = new WeakMap<Element, LiveTimeline>();
const listeners = new WeakMap<Element, (timeline: LiveTimeline | undefined) => void>();

/** The header and the virtualized list can mount in either order, including in pop-outs. */
export function registerLiveTimeline(viewport: TimelineViewport, list: LegendListRef) {
  const column = viewport.scrollNode.closest("[data-chat-column]");
  if (!column) return;
  const timeline = { viewport, list };
  mounted.set(column, timeline);
  listeners.get(column)?.(timeline);
  return () => {
    if (mounted.get(column) !== timeline) return;
    mounted.delete(column);
    listeners.get(column)?.(undefined);
  };
}

export function watchLiveTimeline(
  column: Element,
  listener: (timeline: LiveTimeline | undefined) => void,
) {
  listeners.set(column, listener);
  listener(mounted.get(column));
  return () => {
    listeners.delete(column);
  };
}

/** The timeline that a chat shows now. */
export const timelineIn = (column: Element) => mounted.get(column);

export function inTimeline({ viewport, list }: LiveTimeline, at: LivePoint): Position | null {
  const scroll = viewport.scrollNode;
  if (at.anchor === "timeline") return locate(scroll, at);
  if (!at.anchor.startsWith("row:")) return null;
  const key = at.anchor.slice(4);
  const row = scroll.querySelector(`[data-timeline-row-id="${CSS.escape(key)}"]`);
  if (row) return locate(row, at);

  // A row outside the render buffer has no DOM. Its index still gives us the direction.
  const state = list.getState();
  const index = state.indexByKey(key);
  if (index === undefined) return null;
  const box = scroll.getBoundingClientRect();
  return {
    x: box.left + fraction(at.x) * box.width,
    y: index < state.start ? -Infinity : Infinity,
  };
}

/** Reveal an unmounted row first. Refine against the measured text after the list paints. */
export function navigateTo(
  timeline: LiveTimeline,
  at: LivePoint,
  visibleHeight: number,
  jumping: boolean,
  current: () => boolean,
  arrived: () => void,
) {
  const { viewport, list } = timeline;
  const scroll = viewport.scrollNode;
  const inset = jumping ? visibleHeight / 2 : SCROLL_INSET;
  const align = () => {
    if (!current()) return;
    const max = scroll.scrollHeight - scroll.clientHeight;
    let offset: number;
    if (at.anchor === "start" || at.anchor === "end" || at.anchor === "progress") {
      offset = max * fraction(at.y);
    } else {
      const point = inTimeline(timeline, at);
      if (!point || !Number.isFinite(point.y)) return;
      offset = scroll.scrollTop + point.y - scroll.getBoundingClientRect().top - inset;
    }
    const target = Math.max(0, Math.min(max, offset));
    if (Math.abs(target - scroll.scrollTop) > 1) {
      void list.scrollToOffset({ offset: target, animated: false });
    }
    arrived();
  };

  if (at.anchor.startsWith("row:")) {
    const point = inTimeline(timeline, at);
    if (!point) return;
    if (!Number.isFinite(point.y)) {
      void list
        .scrollToKey({ key: at.anchor.slice(4), animated: false, viewOffset: inset })
        .then(align);
      return;
    }
  }
  align();
}
