import { LegendList, type LegendListRef } from "@legendapp/list/react";
import type {
  LiveClientMessage,
  LivePeer,
  LivePeerId,
  LivePoint,
  LiveServerMessage,
} from "@t3tools/contracts";
import { createElement as h, createRef } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vite-plus/test";
import type { TimelineNavigation, TimelineViewport } from "../components/chat/timelineViewport";
import { LivePointers } from "./LivePointers";
import { locate, pointerAt, scrollAt } from "./pointerPosition";
import { registerLiveTimeline } from "./pointerTimeline";

const column = document.createElement("div");
column.dataset.chatColumn = "";
column.style.cssText =
  "position:fixed;top:0;left:0;width:380px;height:320px;font:16px/20px monospace";
const id = "ana" as LivePeerId;
const peer: LivePeer = {
  id,
  name: "Ana",
  thread: null,
  owner: true,
  at: null,
  scroll: null,
  typing: null,
};
const clicks: LiveClientMessage[] = [];
const send = (msg: LiveClientMessage) => {
  clicks.push(msg);
};

afterEach(() => {
  clicks.length = 0;
  column.replaceChildren();
  column.remove();
});

it("reanchors the same character after wrapping and never captures composer text", () => {
  document.body.append(column);
  column.innerHTML = `<header>Private panel</header><main><div data-timeline-row-id="abc">
    <div data-thread-find-text>Words on a long line about a <b>particular point</b> in the chat</div>
    </div></main><footer data-chat-composer-stack>My private draft</footer>`;
  const scroll = column.querySelector("main")!;
  const row = scroll.firstElementChild as HTMLElement;
  const range = document.createRange();
  range.setStart(row.querySelector("b")!.firstChild!, 3);
  range.collapse(true);
  const initial = range.getBoundingClientRect();
  const at = pointerAt(column, scroll, initial.left, initial.top + 5)!;
  expect(at.anchor).toBe("row:abc");
  expect(at.text?.offset).toBe("Words on a long line about a par".length);

  row.style.width = "190px";
  const wrapped = range.getBoundingClientRect();
  expect(wrapped.top).toBeGreaterThan(initial.top);
  expect(locate(row, at)?.x).toBeCloseTo(wrapped.left);
  expect(locate(row, at)?.y).toBeCloseTo(wrapped.top + wrapped.height / 2);
  row.querySelector("b")!.append("changed");
  expect(locate(row, at)?.x).toBeCloseTo(row.clientWidth * at.x);
  const footer = column.querySelector("footer")!.getBoundingClientRect();
  const privatePoint = pointerAt(column, scroll, 25, footer.top + 10);
  expect(privatePoint?.anchor).toBe("composer");
  expect(privatePoint).not.toHaveProperty("text");
  expect(pointerAt(column, scroll, 20, 10)).toBeNull();
});

it("reuses message offsets until streaming text changes", () => {
  document.body.append(column);
  column.innerHTML = "<div data-thread-find-text>first <b>second</b></div>";
  const body = column.firstElementChild!;
  const walk = vi.spyOn(document, "createTreeWalker");
  try {
    const point = { anchor: "row:test", x: 0, y: 0, text: { offset: 9, length: 12 } };
    for (let i = 0; i < 100; i++) expect(locate(column, point)?.x).toBeGreaterThan(0);
    expect(walk).toHaveBeenCalledTimes(1);
    body.firstChild!.textContent = "more text ";
    expect(locate(column, point)?.x).toBe(0);
    expect(walk).toHaveBeenCalledTimes(2);
  } finally {
    walk.mockRestore();
  }
});

function chat(withComposer = false) {
  document.body.append(column);
  const root = createRoot(column);
  const list = createRef<LegendListRef>();
  const events = new Set<(message: LiveServerMessage) => void>();
  const subscribe = (listener: (message: LiveServerMessage) => void) => {
    events.add(listener);
    return () => {
      events.delete(listener);
    };
  };
  const incoming = (msg: LiveServerMessage) => events.forEach((listener) => listener(msg));
  const stopFollowing = vi.fn();
  const peers = [peer];
  const ref = { current: column };
  const rows = h(LegendList<string>, {
    ref: list,
    data: Array.from({ length: 200 }, (_, i) => String(i)),
    keyExtractor: (item) => item,
    renderItem: ({ item }) =>
      h("div", { "data-timeline-row-id": item, style: { height: 60 } }, "message " + item),
    estimatedItemSize: 60,
    style: { height: 300 },
  });
  const update = (options: { following?: LivePeerId; jump?: LivePoint; visible?: boolean } = {}) =>
    flushSync(() =>
      root.render(
        h(
          "div",
          { style: { height: 300 } },
          rows,
          withComposer &&
            h("footer", {
              "data-chat-composer-stack": true,
              style: { position: "absolute", bottom: 0, width: "100%", height: 20 },
            }),
          h(LivePointers, {
            root: ref,
            peers,
            send,
            subscribe,
            stopFollowing,
            visible: true,
            following: null,
            jump: null,
            ...options,
          }),
        ),
      ),
    );
  update();
  const scroll = list.current!.getScrollableNode()!;
  const navigation = new Set<(event: TimelineNavigation) => void>();
  const viewport: TimelineViewport = {
    scrollNode: scroll,
    subscribe: (fn) => {
      navigation.add(fn);
      return () => navigation.delete(fn);
    },
    navigate: (args) => navigation.forEach((fn) => fn({ source: "command", ...args })),
    holdProgrammaticScroll: () => () => {},
    followReleased: () => {},
    onFollowReleased: () => () => {},
  };
  const detach = registerLiveTimeline(viewport, list.current!);
  const wait = () =>
    vi.waitFor(() => {
      expect(scroll.scrollHeight).toBeGreaterThan(10000);
      expect(scroll.querySelector("[data-timeline-row-id]")).toBeTruthy();
      expect(clicks.some((msg) => msg.type === "scroll")).toBe(true);
      // In the app Tailwind supplies these styles, the isolated fixture has no global stylesheet.
      const layer = column.querySelector<HTMLElement>("[data-live-rings]")!.parentElement!;
      layer.style.cssText = "position:absolute;inset:0;pointer-events:none";
    });
  return {
    incoming,
    update,
    wait,
    scroll,
    stopFollowing,
    wheel: () => navigation.forEach((fn) => fn({ source: "wheel", direction: "up" })),
    [Symbol.dispose]() {
      detach?.();
      root.unmount();
    },
  };
}

it("coalesces moves, sends presses synchronously and hides all activity when switched off", async () => {
  using app = chat();
  await app.wait();
  const row = app.scroll.querySelector<HTMLElement>('[data-timeline-row-id="0"]')!;
  const emit = (type: string, x: number) =>
    row.dispatchEvent(
      new PointerEvent(type, {
        bubbles: true,
        isPrimary: true,
        clientX: x,
        clientY: 25,
        altKey: type === "click",
      }),
    );
  for (let n = 0; n < 30; n++) emit("pointermove", n + 10);
  await vi.waitFor(() => expect(clicks.filter((msg) => msg.type === "move")).toHaveLength(1));
  emit("pointerdown", 50);
  expect(clicks.at(-1)).toMatchObject({ type: "press", at: { anchor: "row:0" } });
  emit("click", 50);
  expect(clicks.at(-1)).toMatchObject({ type: "point", at: { anchor: "row:0" } });
  app.update({ visible: false });
  clicks.length = 0;
  emit("pointerdown", 60);
  emit("click", 60);
  emit("pointermove", 80);
  await new Promise(requestAnimationFrame);
  expect(clicks).toHaveLength(0);
});

it("follows the latest scroll across virtual rows and gives control back on wheel input", async () => {
  using app = chat();
  await app.wait();
  const at = { anchor: "row:150", x: 0.5, y: 0.5 };
  expect(app.scroll.querySelector('[data-timeline-row-id="150"]')).toBeNull();
  app.incoming({ type: "move", id, at });
  const cursor = column.querySelector<HTMLElement>("[data-live-cursor]")!;
  await vi.waitFor(() => expect(cursor.dataset.edge).toBe("down"));
  app.incoming({ type: "scroll", id, at });
  app.update({ following: id });
  await vi.waitFor(() => expect(scrollAt(app.scroll)).toMatchObject({ anchor: at.anchor, y: 0.5 }));
  await vi.waitFor(() => expect(cursor.dataset.edge).toBe(""));
  app.incoming({ type: "press", id, at });
  expect(column.querySelector("[data-live-rings] > span")).toBeTruthy();
  app.wheel();
  expect(app.stopFollowing).toHaveBeenCalledOnce();
  app.incoming({ type: "scroll", id, at: { anchor: "start", x: 0, y: 0 } });
  await new Promise(requestAnimationFrame);
  expect(app.scroll.scrollTop).toBeGreaterThan(8000);
  app.update({ jump: { anchor: "row:50", x: 0.5, y: 0.5 } });
  await vi.waitFor(() => expect(app.scroll.scrollTop).toBeCloseTo(2870, 0));
});

it("keeps a stationary teammate pointer aligned when the composer grows", async () => {
  using app = chat(true);
  await app.wait();
  app.incoming({ type: "move", id, at: { anchor: "composer", x: 0.5, y: 0.5 } });
  const cursor = column.querySelector<HTMLElement>("[data-live-cursor]")!;
  cursor.style.position = "absolute";
  cursor.style.top = "0";
  const stack = column.querySelector("footer")!;
  const checkPosition = () =>
    vi.waitFor(() => {
      const box = stack.getBoundingClientRect();
      expect(cursor.getBoundingClientRect().top).toBeCloseTo(box.top + box.height / 2);
    });
  await checkPosition();
  stack.style.height = "80px";
  await checkPosition();
});

it("does not repeat where it is while nothing changes, and says so again after a leave", async () => {
  using app = chat();
  await app.wait();
  const row = app.scroll.querySelector<HTMLElement>('[data-timeline-row-id="0"]')!;
  const emit = (type: string) =>
    row.dispatchEvent(
      new PointerEvent(type, { bubbles: true, isPrimary: true, clientX: 40, clientY: 25 }),
    );
  const moves = () => clicks.filter((msg) => msg.type === "move");
  const frames = async (count: number) => {
    for (let n = 0; n < count; n++) {
      app.scroll.dispatchEvent(new Event("scroll"));
      await new Promise(requestAnimationFrame);
    }
  };
  emit("pointermove");
  await vi.waitFor(() => expect(moves()).toHaveLength(1));
  clicks.length = 0;
  await frames(10);
  expect(clicks).toHaveLength(0);
  column.dispatchEvent(new PointerEvent("pointerleave"));
  emit("pointermove");
  await vi.waitFor(() => expect(moves()).toHaveLength(2));
  expect(moves()).toMatchObject([{ at: null }, { at: { anchor: "row:0" } }]);
});
