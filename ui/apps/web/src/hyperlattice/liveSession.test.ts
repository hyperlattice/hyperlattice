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

/** A server that the test speaks for. Every retry waits exactly as long as it may. */
async function live() {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(1);
  const sockets: Socket[] = [];
  class Socket {
    static OPEN = 1;
    readyState = 1;
    bufferedAmount = 0;
    sent: { type: string }[] = [];
    onopen = () => {};
    onclose = () => {};
    onmessage = (_event: { data: string }) => {};
    constructor() {
      sockets.push(this);
    }
    send(data: string) {
      this.sent.push(JSON.parse(data));
    }
    close() {}
  }
  vi.stubGlobal("WebSocket", Socket);
  const session = new LiveSession(ThreadId.make("thread"));
  const stop = session.connect(async () => "ws://localhost");
  await vi.advanceTimersByTimeAsync(0);
  const say = (message: object) => sockets.at(-1)!.onmessage({ data: JSON.stringify(message) });
  return {
    session,
    sockets,
    say,
    here: (...peers: object[]) => say({ type: "here", peers }),
    drop: () => sockets.at(-1)!.onclose(),
    names: () => session.read().peers.map(({ name }) => name),
    faces: () => session.read().leaving.map(({ name }) => name),
    [Symbol.dispose]() {
      stop();
      vi.restoreAllMocks();
    },
  };
}
const peer = (id: string, name: string, rest: object = {}) => ({
  id,
  name,
  owner: false,
  thread: "thread",
  at: null,
  scroll: null,
  typing: null,
  ...rest,
});

it("only enables a board for the authorized thread and forgets it on disconnect", async () => {
  using app = await live();
  app.here();
  expect(app.session.read().boardReady).toBe(false);
  app.say({ type: "here", peers: [], boardThread: "thread" });
  expect(app.session.read().boardReady).toBe(true);
  const receive = vi.fn();
  app.session.subscribe(receive);
  const snapshot = { type: "boardSync", self: "me", strokes: [], thread: "thread" };
  app.say({ ...snapshot, thread: "other" });
  app.say(snapshot);
  expect(receive).toHaveBeenCalledExactlyOnceWith(snapshot);
  app.drop();
  expect(app.session.read().boardReady).toBe(false);
});

it("retries by itself, more and more slowly, and says that it is reconnecting", async () => {
  using app = await live();
  expect(app.session.read()).toMatchObject({ connected: false, reconnecting: false });
  app.here();
  app.drop();
  expect(app.session.read()).toMatchObject({ connected: false, reconnecting: true });
  for (const wait of [600, 1200, 2400, 4800, 9600, 19200, 30000, 30000]) {
    const before = app.sockets.length;
    await vi.advanceTimersByTimeAsync(wait - 1);
    expect(app.sockets).toHaveLength(before);
    await vi.advanceTimersByTimeAsync(1);
    expect(app.sockets).toHaveLength(before + 1);
    app.drop();
  }
});

it("retries at once when the computer is online again, and replaces a dead connection", async () => {
  using app = await live();
  app.here();
  app.drop();
  app.session.wake();
  await vi.advanceTimersByTimeAsync(0);
  expect(app.sockets).toHaveLength(2);
  app.here();
  app.session.wake();
  expect(app.sockets[1]!.sent.at(-1)).toEqual({ type: "open", thread: "thread" });
  app.here();
  await vi.advanceTimersByTimeAsync(6000);
  expect(app.sockets).toHaveLength(2);
  app.session.wake();
  await vi.advanceTimersByTimeAsync(6000);
  expect(app.sockets).toHaveLength(3);
});

it("keeps the face of someone who drops for a moment, but not their pointer or draft", async () => {
  using app = await live();
  app.here(peer("a", "Ana", { typing: { draft: { text: "secret", caret: 1 } } }));
  app.say({ type: "left", id: "a" });
  expect([app.names(), app.faces()]).toEqual([[], ["Ana"]]);
  expect(app.session.read().leaving[0]!.typing).toBeNull();
  await vi.advanceTimersByTimeAsync(2000);
  app.say({ type: "peer", peer: peer("a2", "Ana") });
  expect([app.names(), app.faces()]).toEqual([["Ana"], []]);
  app.say({ type: "left", id: "a2" });
  await vi.advanceTimersByTimeAsync(5000);
  expect([app.names(), app.faces()]).toEqual([[], []]);
});

it("follows the same person again after either of you reconnects", async () => {
  using app = await live();
  app.here(peer("a", "Ana"), peer("s", "Sam"));
  app.session.follow("a" as never);
  app.say({ type: "left", id: "a" });
  expect(app.session.read().leader).toMatchObject({ here: false, peer: { name: "Ana" } });
  // One of the owner's devices is someone else, whatever it calls itself.
  app.say({ type: "peer", peer: peer("o", "Ana", { owner: true }) });
  expect(app.session.read().leader?.here).toBe(false);
  app.say({ type: "peer", peer: peer("a2", "Ana") });
  expect(app.session.read().leader).toMatchObject({ here: true, peer: { id: "a2" } });

  app.drop();
  await vi.advanceTimersByTimeAsync(600);
  // The first answer comes before the thread is open.
  app.here();
  expect(app.session.read().leader?.here).toBe(false);
  app.here(peer("a2", "Ana"), peer("s", "Sam"));
  expect(app.session.read()).toMatchObject({ leader: { here: true }, lost: null });
});

it("stops following rather than guess between people with one name", async () => {
  using app = await live();
  app.here(peer("a", "Ana"), peer("b", "Ana"));
  app.session.follow("a" as never);
  app.say({ type: "left", id: "a" });
  app.say({ type: "peer", peer: peer("c", "Ana") });
  expect(app.session.read()).toMatchObject({
    leader: null,
    lost: { name: "Ana", why: "ambiguous" },
  });

  app.here(peer("d", "Sam"));
  app.session.follow("d" as never);
  expect(app.session.read().lost).toBeNull();
  app.session.sharesName = () => true;
  app.say({ type: "left", id: "d" });
  app.say({ type: "peer", peer: peer("e", "Sam") });
  expect(app.session.read()).toMatchObject({ leader: null, lost: { why: "ambiguous" } });
});

it("stops waiting for someone who stays away", async () => {
  using app = await live();
  app.here(peer("a", "Ana"));
  app.session.follow("a" as never);
  app.here();
  await vi.advanceTimersByTimeAsync(59_000);
  expect(app.session.read().leader).not.toBeNull();
  await vi.advanceTimersByTimeAsync(1000);
  expect(app.session.read()).toMatchObject({ leader: null, lost: { name: "Ana", why: "left" } });
});
