import type {
  LiveClientMessage,
  LivePeer,
  LivePeerId,
  LivePoint,
  LiveServerMessage,
} from "@t3tools/contracts";
import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useStableCallback } from "../hooks/useStableCallback";
import { hueOf } from "./Initial";
import { COMPOSER, locate, pointerAt, type Position, scrollAt } from "./pointerPosition";
import { inTimeline, type LiveTimeline, navigateTo, watchLiveTimeline } from "./pointerTimeline";

interface Props {
  root: RefObject<HTMLElement | null>;
  peers: readonly LivePeer[];
  send: (message: LiveClientMessage) => void;
  subscribe: (listener: (message: LiveServerMessage) => void) => () => void;
  following: LivePeerId | null;
  /** Whether someone you follow is expected back. Then scrolling away stops that too. */
  waiting?: boolean;
  stopFollowing: () => void;
  jump: LivePoint | null;
  visible: boolean;
}

/** How often to say where you are while nobody else is here to see it. */
const UNSEEN_MS = 500;

function pulse(layer: HTMLElement, position: Position, color: string, point: boolean) {
  const view = layer.ownerDocument.defaultView;
  const bounds = layer.getBoundingClientRect();
  const ring = layer.ownerDocument.createElement("span");
  ring.className = "absolute size-5 rounded-full border-2";
  ring.style.borderColor = color;
  ring.style.left = position.x - bounds.left - 10 + "px";
  ring.style.top = position.y - bounds.top - 10 + "px";
  // Keep transient rings outside React's ordered list of peer nodes.
  layer.firstElementChild?.append(ring);
  const still = view?.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const animation = ring.animate(
    [
      { opacity: 1, transform: still ? "none" : "scale(0.6)" },
      { opacity: 0, transform: still ? "none" : point ? "scale(3.5)" : "scale(2)" },
    ],
    { duration: point ? 1050 : 430, easing: "ease-out" },
  );
  animation.onfinish = () => ring.remove();
}

function install(
  column: HTMLElement,
  layer: HTMLElement,
  timeline: LiveTimeline | undefined,
  latest: () => Props,
) {
  const view = column.ownerDocument.defaultView ?? window;
  const scroll = timeline?.viewport.scrollNode;
  const { visible, subscribe } = latest();
  const positions = new Map<LivePeerId, LivePoint | null>();
  const scrolls = new Map<LivePeerId, LivePoint | null>();
  let roster: readonly LivePeer[] | undefined;
  let frame = 0;
  let previousSend = -Infinity;
  let mouse: Position | null = null;
  let moved = false;
  let active = false;
  let scrolled = true;
  let later: number | undefined;
  const sent = { move: { text: "", at: 0 }, scroll: { text: "", at: 0 } };
  let following: LivePeerId | null = null;
  let target: LivePoint | null = null;
  let jumping = false;
  let navigating = false;
  let pending: LivePoint | null = null;
  let highlight: LivePoint | null = null;

  let dirty = false;
  const requestFrame = () => {
    if (!frame) frame = view.requestAnimationFrame(paint);
  };
  const schedule = () => {
    dirty = true;
    requestFrame();
  };
  // Finding out what is under the pointer is work for the browser. With nobody here, do it only now
  // and then: someone hidden may still watch, and there is no way to know.
  const requestReport = () => {
    if (positions.size) return requestFrame();
    later ??= view.setTimeout(() => {
      later = undefined;
      requestFrame();
    }, UNSEEN_MS);
  };
  const composer = () => column.querySelector<HTMLElement>(COMPOSER);
  const locatePoint = (at: LivePoint) => {
    if (at.anchor !== "composer") return timeline ? inTimeline(timeline, at) : null;
    const element = composer();
    return element ? locate(element, at) : null;
  };
  const showPulse = (at: LivePoint, color: string, point: boolean) => {
    const position = locatePoint(at);
    if (position && Number.isFinite(position.y)) pulse(layer, position, color, point);
  };

  // A chat that grows while it follows its end reports the same place in every frame. A socket that
  // is busy drops messages, so the same place is still sent once in a while.
  const report = (type: "move" | "scroll", message: LiveClientMessage, now: number) => {
    const text = JSON.stringify(message);
    const last = sent[type];
    if (text === last.text && now - last.at < 1000) return;
    sent[type] = { text, at: now };
    latest().send(message);
  };

  // Capture just the last move in a frame. Even on high refresh rate screens, leave room
  // for clicks and typing when the screen and pointer are both moving.
  const publish = (now: number) => {
    if (!visible || (!moved && !scrolled)) return;
    if (now - previousSend < 10) return requestFrame();
    previousSend = now;
    if (scrolled && scroll && !following)
      report("scroll", { type: "scroll", at: scrollAt(scroll) }, now);
    if (mouse) {
      const at = pointerAt(column, scroll, mouse.x, mouse.y);
      if (active || at) report("move", { type: "move", at }, now);
      active = !!at;
    }
    moved = scrolled = false;
  };

  function paint(now: number) {
    frame = 0;
    // Local motion alone does not change any remote pointer's position.
    if (!dirty) return publish(now);
    dirty = false;
    const { peers } = latest();
    const nodeOf = (i: number) => layer.children.item(i + 1) as HTMLElement | null;
    // Nobody points at anything, so there is nothing to measure while a chat grows.
    if (!target && !highlight && !peers.some(({ id }) => positions.get(id))) {
      for (const i of peers.keys()) {
        const node = nodeOf(i);
        if (node && !node.hidden) node.hidden = true;
      }
      return publish(now);
    }
    const bounds = layer.getBoundingClientRect();
    const top = scroll?.getBoundingClientRect().top ?? bounds.top;
    const bottom = composer()?.getBoundingClientRect().top ?? bounds.bottom;
    if (target && timeline) {
      const at = target;
      const mark = jumping;
      pending = at;
      target = null;
      navigating = true;
      timeline.viewport.navigate({ releasesFollow: true });
      navigating = false;
      navigateTo(
        timeline,
        at,
        bottom - top,
        mark,
        () => pending === at,
        () => {
          if (mark) highlight = at;
          schedule();
        },
      );
    }
    publish(now);
    if (highlight) {
      showPulse(highlight, "var(--primary)", true);
      highlight = null;
    }

    // Transform only the pointer nodes. Moves never trigger a React or timeline render.
    let above = 0;
    let below = 0;
    // Measure everyone before anyone moves, or each of them makes the browser lay out again.
    const points = peers.map(({ id }) => {
      const at = positions.get(id);
      const point = at && locatePoint(at);
      return point && { ...point, anchor: at.anchor };
    });
    for (const [i, point] of points.entries()) {
      const node = nodeOf(i);
      if (!node) continue;
      node.hidden = !point;
      if (!point) continue;
      const x = point.x - bounds.left;
      let y = point.y - bounds.top;
      let edge = "";
      if (point.anchor !== "composer" && point.y < top) {
        y = top - bounds.top + 6 + above++ * 22;
        edge = "up";
      } else if (point.anchor !== "composer" && point.y >= bottom) {
        y = bottom - bounds.top - 26 - below++ * 22;
        edge = "down";
      }
      if (node.dataset.edge !== edge) node.dataset.edge = edge;
      node.style.transform = `translate3d(${x}px, ${y}px, 0)`;
      const label = node.lastElementChild as HTMLElement;
      label.style.transform = `translate(${x + 146 > bounds.width ? "-100%" : "0"}, ${edge ? 0 : y + 40 > bounds.height ? -24 : 15}px)`;
    }
  }

  const receive = subscribe((message) => {
    if (!("id" in message) || !positions.has(message.id)) return;
    if (message.type === "scroll") {
      scrolls.set(message.id, message.at);
      if (message.id !== following) return;
      target = message.at;
      jumping = false;
    } else if (message.type === "move" || message.type === "press") {
      positions.set(message.id, message.at);
      if (message.type === "press") {
        const peer = latest().peers.find((p) => p.id === message.id);
        if (peer) showPulse(message.at, `oklch(0.6 0.16 ${hueOf(peer.name)})`, false);
      }
    } else return;
    schedule();
  });
  const onMove = (event: PointerEvent) => {
    if (!event.isPrimary || (mouse?.x === event.clientX && mouse.y === event.clientY)) return;
    mouse = { x: event.clientX, y: event.clientY };
    moved = true;
    requestReport();
  };
  const onPress = (event: PointerEvent) => {
    if (!event.isPrimary || event.button !== 0) return;
    const at = pointerAt(column, scroll, event.clientX, event.clientY);
    if (at) {
      mouse = { x: event.clientX, y: event.clientY };
      active = true;
      sent.move.text = "";
      latest().send({ type: "press", at });
    }
  };
  const onClick = (event: MouseEvent) => {
    if (event.button !== 0 || !event.altKey || event.metaKey || event.ctrlKey || event.shiftKey)
      return;
    const target = event.target;
    if (
      !(target instanceof view.Element) ||
      target.closest(
        "button, a, input, textarea, select, summary, [contenteditable], [role=button]",
      )
    )
      return;
    const at = pointerAt(column, scroll, event.clientX, event.clientY);
    if (!at?.anchor.startsWith("row:")) return;
    event.preventDefault();
    event.stopPropagation();
    latest().send({ type: "point", at, note: "" });
    showPulse(at, "var(--primary)", true);
  };
  const leave = () => {
    mouse = null;
    if (active) latest().send({ type: "move", at: null });
    active = false;
    sent.move.text = "";
  };
  const onUp = (event: PointerEvent) => {
    if (event.pointerType === "touch") leave();
  };
  const onScroll = () => {
    scrolled = true;
    // Alone, there is no pointer to put back in its place.
    if (positions.size) schedule();
    else if (visible) requestReport();
  };
  const stopNavigation = timeline?.viewport.subscribe((event) => {
    if (navigating || (event.source === "pointer" && !event.onScrollbar)) return;
    target = pending = null;
    if (following || latest().waiting) latest().stopFollowing();
    following = null;
  });
  const events = new view.AbortController();
  const capture = { capture: true, signal: events.signal };
  if (visible) {
    column.addEventListener("pointermove", onMove, capture);
    column.addEventListener("pointerdown", onPress, capture);
    column.addEventListener("pointerup", onUp, capture);
    column.addEventListener("pointercancel", leave, capture);
    column.addEventListener("pointerleave", leave, { signal: events.signal });
    column.addEventListener("click", onClick, capture);
    view.addEventListener("blur", leave, { signal: events.signal });
  }
  column.addEventListener("scroll", onScroll, capture);
  const resize = new view.ResizeObserver(onScroll);
  resize.observe(column);
  const stack = composer();
  if (stack) resize.observe(stack);
  if (scroll) resize.observe(scroll);
  const mutations = new view.MutationObserver(schedule);

  return {
    update() {
      const props = latest();
      const peers = props.peers;
      if (peers !== roster) {
        // Someone new, or a server that was asked who is here, knows nothing of where you are.
        scrolled = true;
        sent.scroll.text = sent.move.text = "";
        mutations.disconnect();
        if (scroll && peers.length)
          mutations.observe(scroll, { childList: true, subtree: true, characterData: true });
        roster = peers;
        positions.clear();
        scrolls.clear();
        for (const peer of peers) {
          positions.set(peer.id, peer.at);
          scrolls.set(peer.id, peer.scroll);
        }
      }
      if (following !== props.following) {
        following = props.following;
        pending = null;
        const position = following ? scrolls.get(following) : null;
        target = following ? (position ?? positions.get(following) ?? null) : null;
        jumping = !position;
      }
      schedule();
    },
    jump(at: LivePoint) {
      target = at;
      jumping = true;
      schedule();
    },
    dispose() {
      events.abort();
      receive();
      stopNavigation?.();
      resize.disconnect();
      mutations.disconnect();
      view.cancelAnimationFrame(frame);
      view.clearTimeout(later);
      pending = null;
      leave();
    },
  };
}

export function LivePointers(props: Props) {
  const { root, peers, following, visible, jump, subscribe } = props;
  const [column, setColumn] = useState<HTMLElement | null>(null);
  const [timeline, setTimeline] = useState<LiveTimeline>();
  const latest = useStableCallback(() => props);
  const layer = useRef<HTMLDivElement>(null);
  const pointers = useRef<ReturnType<typeof install> | null>(null);
  useEffect(() => {
    const element = root.current;
    if (!element) return;
    setColumn(element);
    return watchLiveTimeline(element, setTimeline);
  }, [root]);
  useLayoutEffect(() => {
    if (!column || !layer.current) return;
    const current = install(column, layer.current, timeline, latest);
    pointers.current = current;
    current.update();
    return () => {
      pointers.current = null;
      current.dispose();
    };
  }, [column, timeline, visible, subscribe, latest]);
  useLayoutEffect(() => pointers.current?.update(), [peers, following]);
  // Once for each jump, not again when the chat gets a new list.
  const jumped = useRef<LivePoint | null>(null);
  useLayoutEffect(() => {
    if (!jump || !timeline || jumped.current === jump) return;
    jumped.current = jump;
    pointers.current?.jump(jump);
  }, [jump, timeline]);

  if (!column) return null;
  return createPortal(
    <div
      ref={layer}
      aria-hidden="true"
      className="pointer-events-none absolute inset-0 z-[32] select-none overflow-hidden"
    >
      <div data-live-rings />
      {peers.map(({ id, name }) => (
        <div key={id} data-live-cursor={id} className="group/cursor absolute top-0 left-0" hidden>
          <svg
            className="absolute drop-shadow-sm group-data-[edge=up]/cursor:hidden group-data-[edge=down]/cursor:hidden"
            width="17"
            height="20"
            viewBox="0 0 17 20"
          >
            <path
              d="M1.2 1.2 15.7 12.9 8 13.2 3.6 18.5Z"
              fill={`oklch(0.6 0.16 ${hueOf(name)})`}
              stroke="white"
              strokeWidth="1.5"
              strokeLinejoin="round"
            />
          </svg>
          <span
            className="absolute left-2 block max-w-32 truncate rounded-md px-1.5 py-0.5 text-[11px] leading-4 font-medium text-white shadow-sm"
            style={{ background: `oklch(0.45 0.13 ${hueOf(name)})` }}
          >
            <span className="hidden group-data-[edge=up]/cursor:inline">↑ </span>
            <span className="hidden group-data-[edge=down]/cursor:inline">↓ </span>
            <bdi>{name}</bdi>
          </span>
        </div>
      ))}
    </div>,
    column,
  );
}
