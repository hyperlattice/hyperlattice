import { ThreadId, type LiveServerMessage } from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import { describe, expect, it, vi } from "vite-plus/test";
import { makeLiveRoom } from "./liveRoom.ts";
import type { Family } from "./sharing.ts";

const typing = { type: "typing", typing: { draft: { text: "planning", caret: 8 } } };
const at = { x: 0.5, y: 0.4, anchor: "composer" };
const project = "work";
const thread = ThreadId.make("chat");

function setup() {
  const shared = new Set<string>([project]);
  const readAudience = vi.fn(() => {
    const snapshot = new Set(shared);
    return ([{ project }]: Family) => new Set(snapshot.has(project) ? ["Sam", "Lee"] : []);
  });
  const room = makeLiveRoom(
    (id) =>
      Effect.succeed([
        { id, project: id === "private" ? "personal" : project, created: 0, parent: null },
      ]),
    readAudience,
  );
  function join(name: string | null, target: string = thread) {
    const messages: LiveServerMessage[] = [];
    const stop = vi.fn();
    const client = room.connect(
      name === null ? null : { name, link: name },
      (message) => messages.push(message),
      stop,
      0,
    );
    const send = (message: unknown, time = 0) =>
      Effect.runSync(client.receive(JSON.stringify(message), time));
    send({ type: "hello", visible: true, name: "Owner" });
    send({ type: "open", thread: target });
    return { messages, send, stop, close: client.close };
  }
  return { room, shared, join, readAudience };
}

describe("live room", () => {
  it("uses the authenticated guest name and limits clicks and drafts to this thread", () => {
    const { join } = setup();
    const owner = join(null);
    const elsewhere = join("Sam", "other");
    const guest = join("Lee");
    expect(owner.messages.at(-1)).toMatchObject({
      type: "peer",
      peer: { name: "Lee", owner: false },
    });
    guest.send({ type: "press", at });
    guest.send(typing);
    expect(owner.messages.at(-2)).toMatchObject({ type: "press", at });
    expect(owner.messages.at(-1)).toMatchObject(typing);
    expect(elsewhere.messages).toEqual(Array(2).fill({ type: "here", peers: [] }));
    guest.send({ type: "open", thread: "other" });
    expect(owner.messages.at(-1)).toMatchObject({ type: "left" });
    expect(elsewhere.messages.at(-1)).toMatchObject({
      type: "peer",
      peer: { at: null, typing: null },
    });
  });

  it("keeps private threads out of guest snapshots and never replays a newly shared draft", () => {
    const { join, shared } = setup();
    const owner = join(null, "private");
    owner.send(typing);
    const guest = join("Lee", "private");
    owner.send({ type: "press", at });
    expect(guest.messages).toEqual(Array(2).fill({ type: "here", peers: [] }));
    shared.add("personal");
    expect(join("Sam", "private").messages.at(-1)).toEqual({ type: "here", peers: [] });
    expect(owner.stop).toHaveBeenCalledOnce();
  });

  it("clears hidden state and expires old drafts and abandoned sockets", () => {
    const { room, join } = setup();
    const owner = join(null);
    const guest = join("Lee");
    guest.send(typing);
    guest.send({ type: "hello", visible: false, name: "Lee" });
    guest.send(typing);
    expect(owner.messages.at(-1)).toMatchObject({ type: "left" });
    guest.send({ type: "hello", visible: true, name: "Lee" });
    expect(owner.messages.at(-1)).toMatchObject({ type: "peer", peer: { typing: null } });
    guest.send(typing);
    room.tick(8000);
    expect(owner.messages.at(-1)).toMatchObject({ type: "typing", typing: null });
    owner.send({ type: "hello", visible: true, name: "Owner" }, 85000);
    room.tick(90000);
    guest.close();
    expect(guest.stop).toHaveBeenCalledOnce();
    expect(owner.messages.at(-1)).toMatchObject({ type: "left" });
    expect(owner.stop).not.toHaveBeenCalled();
  });

  it("updates recipients when a hidden viewer changes threads or leaves", () => {
    const { join } = setup();
    const first = join(null);
    const second = join(null, "other");
    const viewer = join("Lee");
    viewer.send({ type: "hello", name: "Lee", visible: false });
    first.send(typing);
    expect(viewer.messages.at(-1)).toMatchObject(typing);
    viewer.send({ type: "open", thread: "other" });
    const count = viewer.messages.length;
    first.send(typing);
    expect(viewer.messages).toHaveLength(count);
    second.send({ type: "press", at });
    expect(viewer.messages).toHaveLength(count + 1);
    viewer.close();
    second.send(typing);
    expect(viewer.messages).toHaveLength(count + 1);
  });

  it("reads sharing once per active refresh and checks each window independently", () => {
    const { room, shared, join, readAudience } = setup();
    room.refreshSharing();
    expect(readAudience).not.toHaveBeenCalled();
    const guest = join("Lee");
    const owner = join(null, "private");
    readAudience.mockClear();
    room.refreshSharing();
    expect(readAudience).toHaveBeenCalledOnce();
    shared.clear();
    room.refreshSharing();
    expect(readAudience).toHaveBeenCalledTimes(2);
    expect(guest.stop).toHaveBeenCalledOnce();
    expect(owner.stop).not.toHaveBeenCalled();
  });

  it("disconnects on project revocation, thread moves and deletion", () => {
    const { room, shared, join } = setup();
    const guest = join("Lee");
    shared.clear();
    room.refreshSharing();
    expect(guest.stop).toHaveBeenCalledOnce();
    const owner = join(null);
    room.threadChanged(thread, "personal");
    expect(owner.stop).toHaveBeenCalledOnce();
    const next = join(null);
    room.threadChanged(thread, null);
    expect(next.stop).toHaveBeenCalledOnce();
  });
});
