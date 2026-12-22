/** One room per server. No cursor, draft or note enters a thread's history. */
import {
  LIVE_MAX_BYTES,
  LIVE_MAX_RATE,
  LiveClientMessage,
  type LivePeer,
  LivePeerId,
  type LiveServerMessage,
  type ProjectId,
  type ThreadId,
} from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

const decode = Schema.decodeUnknownOption(Schema.fromJsonString(LiveClientMessage));
const cleared = { at: null, scroll: null, typing: null };
const TYPING_MS = 8_000;
const IDLE_MS = 90_000;

interface Window {
  peer: LivePeer;
  visible: boolean;
  project: ProjectId | null;
  opening: ThreadId | null;
  shared: boolean;
  lastFrame: number;
  lastTyping: number;
  /** Rebuild visibility on membership changes, never on the pointer hot path. */
  viewers: Set<Window>;
  send: (message: LiveServerMessage) => void;
  close: () => void;
}

function canSee(to: Window, from: Window) {
  return (
    to !== from &&
    from.visible &&
    from.peer.thread !== null &&
    to.peer.thread === from.peer.thread &&
    to.project === from.project &&
    to.shared === from.shared
  );
}

export function makeLiveRoom(
  projectOf: (thread: ThreadId) => Effect.Effect<ProjectId | null>,
  sharedProjects: () => ReadonlySet<string>,
) {
  const windows = new Set<Window>();

  function here(to: Window) {
    const peers: LivePeer[] = [];
    for (const from of windows) {
      if (canSee(to, from)) {
        from.viewers.add(to);
        peers.push(from.peer);
      } else from.viewers.delete(to);
    }
    to.send({ type: "here", peers });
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

  // Never replay a private draft when a project becomes shared. Affected windows rejoin
  // with a fresh lookup, as they do when the daemon closes links on a permissions change.
  function refreshSharing() {
    if (!windows.size) return;
    const shared = sharedProjects();
    for (const client of windows) {
      if (client.project && shared.has(client.project) !== client.shared) client.close();
    }
  }

  function threadChanged(thread: ThreadId, project: ProjectId | null) {
    for (const client of windows) {
      if (
        client.opening === thread ||
        (client.peer.thread === thread && client.project !== project)
      ) {
        client.close();
      }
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

  function connect(guestName: string | null, send: Window["send"], stop: () => void, now: number) {
    const id = LivePeerId.make(crypto.randomUUID());
    const client: Window = {
      peer: { id, owner: guestName === null, name: "", thread: null, ...cleared },
      visible: false,
      project: null,
      opening: null,
      shared: false,
      lastFrame: now,
      lastTyping: 0,
      viewers: new Set(),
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
        const name = (guestName ?? msg.name).trim() || (client.peer.owner ? "Owner" : "Guest");
        if (first) refreshSharing();
        if (!first && name === client.peer.name && msg.visible === client.visible) return;
        client.visible = msg.visible;
        client.peer = { ...client.peer, name, ...(msg.visible ? {} : cleared) };
        if (first) here(client);
        announce(client);
        return;
      }
      if (!client.peer.name) return client.close();
      if (msg.type === "open") {
        client.opening = msg.thread;
        const project = msg.thread ? yield* projectOf(msg.thread) : null;
        client.opening = null;
        if (!windows.has(client)) return;
        const shared = project !== null && sharedProjects().has(project);
        const allowed = project !== null && (shared || client.peer.owner);
        client.project = allowed ? project : null;
        client.shared = shared;
        client.peer = { ...client.peer, thread: allowed ? msg.thread : null, ...cleared };
        here(client);
        announce(client);
        return;
      }
      const { thread, name } = client.peer;
      if (!client.visible || !thread) return;
      switch (msg.type) {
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
