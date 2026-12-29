/** One room per server. No cursor, draft or note enters a thread's history. */
import {
  type BoardStroke,
  editBoard,
  LIVE_MAX_BYTES,
  LIVE_MAX_RATE,
  LiveClientMessage,
  type LivePeer,
  LivePeerId,
  type LiveServerMessage,
  type ThreadId,
} from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import type { Family } from "./sharing.ts";

const decode = Schema.decodeUnknownOption(Schema.fromJsonString(LiveClientMessage));
const cleared = { at: null, scroll: null, typing: null };
const TYPING_MS = 8_000;
const IDLE_MS = 90_000;

interface Window {
  peer: LivePeer;
  visible: boolean;
  /** The guest's link, or null for the owner. */
  link: string | null;
  family: Family | null;
  opening: ThreadId | null;
  /** The guests who may read the thread, as one text to compare. */
  audience: string;
  lastFrame: number;
  lastTyping: number;
  /** Rebuild visibility on membership changes, never on the pointer hot path. */
  viewers: Set<Window>;
  /** Shared only by windows with identical thread and audience. Last departure drops the board. */
  board: { strokes: readonly BoardStroke[] };
  drawing: boolean;
  send: (message: LiveServerMessage) => void;
  close: () => void;
}

function canSee(to: Window, from: Window) {
  return (
    to !== from &&
    from.visible &&
    from.peer.thread !== null &&
    to.peer.thread === from.peer.thread &&
    to.audience === from.audience
  );
}

export function makeLiveRoom(
  lookUp: (thread: ThreadId) => Effect.Effect<Family | null>,
  readAudience: () => (family: Family) => ReadonlySet<string>,
) {
  const listed = (links: ReadonlySet<string>) => JSON.stringify([...links].sort());
  const windows = new Set<Window>();

  function here(to: Window) {
    const peers: LivePeer[] = [];
    for (const from of windows) {
      if (canSee(to, from)) {
        from.viewers.add(to);
        peers.push(from.peer);
      } else from.viewers.delete(to);
    }
    to.send({ type: "here", peers, ...(to.peer.thread ? { boardThread: to.peer.thread } : {}) });
  }

  function announce(from: Window) {
    for (const to of windows) {
      if (canSee(to, from)) {
        from.viewers.add(to);
        to.send({ type: "peer", peer: from.peer });
      } else if (from.viewers.delete(to)) {
        to.send({ type: "left", id: from.peer.id });
      }
    }
  }

  function broadcast(from: Window, message: LiveServerMessage) {
    for (const to of from.viewers) to.send(message);
  }

  // Never replay a private draft when a thread becomes shared. Affected windows rejoin
  // with a fresh lookup, as they do when the daemon closes links on a permissions change.
  function refreshSharing() {
    let audience: ReturnType<typeof readAudience> | undefined;
    for (const client of windows) {
      if (!client.family) continue;
      audience ??= readAudience();
      if (listed(audience(client.family)) !== client.audience) client.close();
    }
  }

  function threadChanged(thread: ThreadId, project: string | null) {
    for (const client of windows) {
      const before = client.family?.find(({ id }) => id === thread);
      if (client.opening === thread || (before && before.project !== project)) client.close();
    }
  }

  function tick(now: number) {
    for (const client of windows) {
      if (now - client.lastFrame >= (client.peer.name ? IDLE_MS : 10_000)) {
        client.close();
      } else if (client.peer.typing && now - client.lastTyping >= TYPING_MS) {
        client.peer = { ...client.peer, typing: null };
        broadcast(client, { type: "typing", id: client.peer.id, typing: null });
      }
    }
  }

  function connect(
    guest: { readonly name: string; readonly link: string } | null,
    send: Window["send"],
    stop: () => void,
    now: number,
  ) {
    const id = LivePeerId.make(crypto.randomUUID());
    const client: Window = {
      peer: { id, owner: guest === null, name: "", thread: null, ...cleared },
      visible: false,
      link: guest?.link ?? null,
      family: null,
      opening: null,
      audience: "",
      lastFrame: now,
      lastTyping: 0,
      viewers: new Set(),
      board: { strokes: [] },
      drawing: false,
      send,
      close() {
        if (!windows.delete(client)) return;
        for (const from of windows) from.viewers.delete(client);
        client.visible = false;
        announce(client);
        stop();
      },
    };
    windows.add(client);
    let rateStart = now;
    let frames = 0;
    let lastPoint = -Infinity;
    let lastSync = -Infinity;

    const receive = Effect.fnUntraced(function* (frame: string | Uint8Array, time: number) {
      if (!windows.has(client)) return;
      client.lastFrame = time;
      if (time - rateStart >= 1000) {
        rateStart = time;
        frames = 0;
      }
      if (
        ++frames > LIVE_MAX_RATE ||
        typeof frame !== "string" ||
        Buffer.byteLength(frame) > LIVE_MAX_BYTES
      ) {
        return client.close();
      }
      const decoded = decode(frame);
      if (Option.isNone(decoded)) return client.close();
      const msg = decoded.value;
      if (msg.type === "hello") {
        const first = !client.peer.name;
        const name = (guest?.name ?? msg.name).trim() || (client.peer.owner ? "Owner" : "Guest");
        if (first) refreshSharing();
        if (!first && name === client.peer.name && msg.visible === client.visible) return;
        client.visible = msg.visible;
        if (!msg.visible) client.drawing = false;
        client.peer = { ...client.peer, name, ...(msg.visible ? {} : cleared) };
        if (first) here(client);
        announce(client);
        return;
      }
      if (!client.peer.name) return client.close();
      if (msg.type === "open") {
        client.opening = msg.thread;
        const family = msg.thread ? yield* lookUp(msg.thread) : null;
        client.opening = null;
        if (!windows.has(client)) return;
        const readers = family ? readAudience()(family) : new Set<string>();
        const allowed = family !== null && (client.link === null || readers.has(client.link));
        client.family = allowed ? family : null;
        const audience = listed(readers);
        const sibling =
          allowed &&
          [...windows].find(
            (other) => other.peer.thread === msg.thread && other.audience === audience,
          );
        // A wake-up probes the same thread with another open, even during a pen drag.
        if (!sibling || sibling.board !== client.board) client.drawing = false;
        client.board = sibling ? sibling.board : { strokes: [] };
        client.audience = audience;
        client.peer = { ...client.peer, thread: allowed ? msg.thread : null, ...cleared };
        here(client);
        announce(client);
        return;
      }
      const { thread, name } = client.peer;
      if (msg.type === "boardSync") {
        if (thread && time - lastSync >= 100) {
          lastSync = time;
          client.send({ type: "boardSync", thread, self: id, strokes: client.board.strokes });
        }
        return;
      }
      if (!client.visible || !thread) return;
      switch (msg.type) {
        case "board": {
          const { edit } = msg;
          if (edit.tool === "draw" && !client.drawing) return;
          if (edit.tool !== "pointer") {
            client.drawing = edit.tool === "start" || edit.tool === "draw";
            client.board.strokes = editBoard(client.board.strokes, id, edit);
          }
          const event = { type: "board", thread, author: id, edit } as const;
          if (edit.tool !== "pointer") client.send(event);
          broadcast(client, event);
          return;
        }
        case "move":
        case "press":
          client.peer = { ...client.peer, at: msg.at };
          break;
        case "scroll":
          client.peer = { ...client.peer, scroll: msg.at };
          break;
        case "typing":
          client.peer = { ...client.peer, typing: msg.typing };
          client.lastTyping = time;
          break;
        case "point":
          if (time - lastPoint >= 1000) {
            lastPoint = time;
            broadcast(client, { ...msg, id, thread, name });
          }
          return;
      }
      broadcast(client, { ...msg, id });
    });
    return { receive, close: client.close };
  }

  function closeAll() {
    for (const client of windows) client.close();
  }

  return { connect, tick, refreshSharing, threadChanged, closeAll };
}
