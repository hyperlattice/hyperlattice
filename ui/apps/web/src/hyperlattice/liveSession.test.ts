import { LIVE_MAX_DRAFT, ThreadId } from "@t3tools/contracts";
import { afterEach, expect, it, vi } from "vite-plus/test";
import { LiveSession, typingSession } from "./liveSession";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("keeps text private by default and clears the typing signal when idle", () => {
  vi.useFakeTimers();
  const send = vi.fn();
  const session = typingSession(send, false);
  session.change("secret", 6, true);
  session.change("secret", 2, false);
  vi.advanceTimersByTime(4000);
  expect(send.mock.calls).toEqual([
    [{ type: "typing", typing: {} }],
    [{ type: "typing", typing: null }],
  ]);
});

it("shares only edited drafts and caret moves in the same draft", () => {
  vi.useFakeTimers();
  const send = vi.fn();
  const session = typingSession(send, true);
  session.change("restored", 3, false);
  expect(send).not.toHaveBeenCalled();
  session.change("hello", 5, true);
  session.change("hello", 2, false);
  expect(send).toHaveBeenLastCalledWith({
    type: "typing",
    typing: { draft: { text: "hello", caret: 2 } },
  });
  session.change("hello", 2, false);
  expect(send).toHaveBeenCalledTimes(2);
  session.change("history", 1, false);
  expect(send).toHaveBeenLastCalledWith({ type: "typing", typing: null });
  session.change("x".repeat(LIVE_MAX_DRAFT + 1), 1, true);
  expect(send).toHaveBeenLastCalledWith({ type: "typing", typing: {} });
  session.clear();
  expect(send).toHaveBeenLastCalledWith({ type: "typing", typing: null });
});

it("drops stale presence and does not replay drafts when reconnecting", async () => {
  vi.useFakeTimers();
  const sockets: MockSocket[] = [];
  class MockSocket {
    static OPEN = 1;
    readyState = 1;
    bufferedAmount = 0;
    sent: unknown[] = [];
    constructor() {
      sockets.push(this);
    }
    send(data: string) {
      this.sent.push(JSON.parse(data));
    }
    close() {}
    onopen() {}
    onclose() {}
    onmessage(_event: { data: string }) {}
  }
  vi.stubGlobal("WebSocket", MockSocket);
  const session = new LiveSession(ThreadId.make("thread"));
  session.setPresence("Alex", true);
  const stop = session.connect(async () => "ws://localhost");
  await vi.advanceTimersByTimeAsync(0);
  const first = sockets[0]!;
  first.onopen();
  first.onmessage({ data: JSON.stringify({ type: "here", peers: [] }) });
  expect(session.read().connected).toBe(true);
  session.send({ type: "typing", typing: { draft: { text: "secret", caret: 6 } } });
  session.setPresence("Alex", false);
  expect(first.sent.at(-1)).toEqual({ type: "hello", name: "Alex", visible: false });
  await vi.advanceTimersByTimeAsync(20000);
  expect(first.sent.at(-1)).toEqual({ type: "hello", name: "Alex", visible: false });
  expect(sockets).toHaveLength(1);
  first.onclose();
  expect(session.read().connected).toBe(false);
  await vi.advanceTimersByTimeAsync(600);
  sockets[1]!.onopen();
  expect(sockets[1]!.sent).toEqual([
    { type: "hello", name: "Alex", visible: false },
    { type: "open", thread: "thread" },
  ]);
  stop();
  expect(vi.getTimerCount()).toBe(0);
});
