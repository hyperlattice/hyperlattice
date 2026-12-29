import {
  LIVE_MAX_DRAFT,
  LiveServerMessage,
  type LiveClientMessage,
  type LivePeer,
  type LivePeerId,
  type ThreadId,
} from "@t3tools/contracts";
import * as Schema from "effect/Schema";

const decode = Schema.decodeUnknownOption(Schema.fromJsonString(LiveServerMessage));
type Listener = (message: LiveServerMessage) => void;
/** Whom you follow. `here` is false while they, or you, are reconnecting. */
type Leader = { peer: LivePeer; here: boolean };
/** Why following ended by itself: they stayed away, or their name no longer tells who they are. */
export type Lost = { name: string; why: "left" | "ambiguous" };
type Snapshot = {
  connected: boolean;
  boardReady: boolean;
  /** Not connected now, but it was before. */
  reconnecting: boolean;
  /**
   * Everyone else here, by name, so that nobody changes places when they reconnect. What they do
   * after that comes as events, and what they type in `readWriters`.
   */
  peers: readonly LivePeer[];
  /** They left a moment ago and may be back at once. Only for their faces. */
  leaving: readonly LivePeer[];
  leader: Leader | null;
  lost: Lost | null;
};
type Send = (message: LiveClientMessage) => void;

/** Long enough to reconnect, short enough that nobody who left seems to be here. */
const LEAVING_MS = 5000;
/** How long to wait for someone you follow, counted while you are connected yourself. */
const RETURN_MS = 60_000;
const FIRST_DELAY = 600;
const MAX_DELAY = 30_000;
/** A server that is there answers much sooner. */
const ANSWER_MS = 5000;
const HEARTBEAT_MS = 20_000;

/** A connection has a new peer ID, so this is all that a peer who returns has in common. */
const looksLike = (a: LivePeer, b: LivePeer) => a.name === b.name && a.owner === b.owner;
export const byName = (a: LivePeer, b: LivePeer) => a.name.localeCompare(b.name);

export type DraftChange = (text: string, caret: number, edited: boolean) => void;

/** Never buffer a draft to replay after a reconnect. An edit starts a short typing session. */
export function typingSession(send: Send, shareText: boolean) {
  let idle: ReturnType<typeof setTimeout> | undefined;
  let last = 0;
  let shared: string | undefined;
  let lastCaret = -1;
  const clear = () => {
    if (idle === undefined) return;
    clearTimeout(idle);
    idle = undefined;
    shared = undefined;
    send({ type: "typing", typing: null });
  };
  const change: DraftChange = (text, caret, edited) => {
    if (!text) return clear();
    if (!edited && shared === undefined) return;
    if (!edited && text !== shared) return clear();
    const now = Date.now();
    const value = shareText && text.length <= LIVE_MAX_DRAFT ? text : undefined;
    const offset = value === undefined ? -1 : Math.max(0, Math.min(text.length, caret));
    if (idle === undefined || value !== shared || lastCaret !== offset || now - last >= 1500) {
      const draft = value === undefined ? null : { text: value, caret: offset };
      shared = value;
      lastCaret = offset;
      send({ type: "typing", typing: draft ? { draft } : {} });
      last = now;
    }
    clearTimeout(idle);
    idle = setTimeout(clear, 4000);
  };
  return { change, clear };
}

/** A single open thread. High-frequency updates bypass React, including the chat itself. */
export class LiveSession {
  private snapshot: Snapshot = {
    connected: false,
    boardReady: false,
    reconnecting: false,
    peers: [],
    leaving: [],
    leader: null,
    lost: null,
  };
  private readonly changes = new Set<() => void>();
  private readonly events = new Set<Listener>();
  private readonly peers = new Map<LivePeerId, LivePeer>();
  private readonly leaving = new Map<
    LivePeerId,
    { peer: LivePeer; timer: ReturnType<typeof setTimeout> }
  >();
  private socket: WebSocket | null = null;
  private wasConnected = false;
  private leader: LivePeer | null = null;
  /** Everyone who looked like the leader when they were last here, themselves included. */
  private alike = new Set<LivePeerId>();
  private giveUp: ReturnType<typeof setTimeout> | undefined;
  private lost: Lost | null = null;
  private writers: readonly LivePeer[] = [];

  constructor(
    private readonly thread: ThreadId,
    /** Whether you know several people with this name. */
    public sharesName: (name: string) => boolean = () => false,
  ) {}

  read = () => this.snapshot;
  /** Who types now. Apart from the rest, or each letter of a shared draft would renew all of it. */
  readWriters = () => this.writers;
  watch = (listener: () => void) => {
    this.changes.add(listener);
    return () => {
      this.changes.delete(listener);
    };
  };
  subscribe = (listener: Listener) => {
    this.events.add(listener);
    return () => {
      this.events.delete(listener);
    };
  };

  private refresh(connected: boolean, boardReady = this.snapshot.boardReady) {
    this.wasConnected ||= connected;
    this.findLeader(connected);
    const { leader } = this;
    this.snapshot = {
      connected,
      boardReady: connected && boardReady,
      reconnecting: !connected && this.wasConnected,
      peers: [...this.peers.values()].sort(byName),
      leaving: [...this.leaving.values()].map(({ peer }) => peer),
      leader: leader && { peer: leader, here: this.peers.has(leader.id) },
      lost: this.lost,
    };
    this.refreshWriters();
  }

  private refreshWriters() {
    const writers = [...this.peers.values()].filter((peer) => peer.typing !== null).sort(byName);
    if (writers.length > 0 || this.writers.length > 0) this.writers = writers;
    for (const listener of this.changes) listener();
  }

  private remove(id: LivePeerId) {
    const peer = this.peers.get(id);
    if (!peer) return false;
    this.peers.delete(id);
    const timer = setTimeout(() => {
      this.leaving.delete(id);
      this.refresh(this.snapshot.connected);
    }, LEAVING_MS);
    this.leaving.set(id, { peer: { ...peer, at: null, typing: null }, timer });
    return true;
  }

  private add(peer: LivePeer) {
    if (!this.peers.has(peer.id)) {
      const back = this.leaving.has(peer.id)
        ? peer.id
        : [...this.leaving].find(([, left]) => looksLike(left.peer, peer))?.[0];
      if (back) {
        clearTimeout(this.leaving.get(back)?.timer);
        this.leaving.delete(back);
      }
    }
    this.peers.set(peer.id, peer);
  }

  /** Follows the same person in their new connection, but never a guess. */
  private findLeader(connected: boolean) {
    const { leader } = this;
    if (!leader) return;
    const now = this.peers.get(leader.id);
    if (now) {
      this.leader = now;
      this.alike = new Set(
        [...this.peers.values()].filter((peer) => looksLike(peer, now)).map(({ id }) => id),
      );
      return this.stopWaiting();
    }
    if (!connected) return this.stopWaiting();
    const others = [...this.peers.values()].filter((peer) => looksLike(peer, leader));
    const [back] = others.filter(({ id }) => !this.alike.has(id));
    if (back) {
      if (others.length > 1 || this.alike.size > 1 || this.sharesName(leader.name)) {
        return this.lose("ambiguous");
      }
      this.leader = back;
      this.alike = new Set([back.id]);
      return this.stopWaiting();
    }
    this.giveUp ??= setTimeout(() => {
      this.lose(others.length ? "ambiguous" : "left");
      this.refresh(this.snapshot.connected);
    }, RETURN_MS);
  }

  private stopWaiting() {
    clearTimeout(this.giveUp);
    this.giveUp = undefined;
  }

  private lose(why: Lost["why"]) {
    if (this.leader) this.lost = { name: this.leader.name, why };
    this.leader = null;
    this.stopWaiting();
  }

  follow = (id: LivePeerId | null) => {
    this.leader = (id && this.peers.get(id)) || null;
    this.lost = null;
    this.stopWaiting();
    this.refresh(this.snapshot.connected);
  };

  private receive(message: LiveServerMessage) {
    switch (message.type) {
      case "here": {
        const here = message.peers.filter((peer) => peer.thread === this.thread);
        for (const id of this.peers.keys()) {
          if (!here.some((peer) => peer.id === id)) this.remove(id);
        }
        for (const peer of here) this.add(peer);
        break;
      }
      case "peer":
        if (message.peer.thread === this.thread) this.add(message.peer);
        else if (!this.remove(message.peer.id)) return;
        break;
      case "left":
        if (!this.remove(message.id)) return;
        break;
      case "boardSync":
      case "board":
      case "point":
        if (message.thread !== this.thread) return;
        break;
      default: {
        const peer = this.peers.get(message.id);
        if (!peer) return;
        if (message.type === "typing") {
          if (peer.typing && message.typing && !peer.typing.draft && !message.typing.draft) return;
          this.peers.set(peer.id, { ...peer, typing: message.typing });
        } else if (message.type === "scroll")
          this.peers.set(peer.id, { ...peer, scroll: message.at });
        else this.peers.set(peer.id, { ...peer, at: message.at });
      }
    }
    if (message.type === "typing") this.refreshWriters();
    else if (message.type === "here" || message.type === "peer" || message.type === "left") {
      this.refresh(true, message.type === "here" ? message.boardThread === this.thread : undefined);
    }
    for (const listener of this.events) listener(message);
  }

  send: Send = (message) => {
    const ws = this.socket;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    if (
      ws.bufferedAmount > 8192 &&
      (message.type === "move" ||
        message.type === "scroll" ||
        (message.type === "board" && message.edit.tool === "pointer"))
    ) return;
    if (ws.bufferedAmount > 64 * 1024) {
      ws.close();
      return;
    }
    ws.send(JSON.stringify(message));
  };

  private presence: Extract<LiveClientMessage, { type: "hello" }> = {
    type: "hello",
    name: "",
    visible: false,
  };

  setPresence(name: string, visible: boolean) {
    this.presence = { type: "hello", name, visible };
    this.send(this.presence);
  }

  /**
   * The computer is online again, so do not sit out a long wait. A socket can also outlive the
   * network under it without a word, so an open one must answer: every `open` gets a `here`.
   */
  wake = () => this.hurry();
  private hurry = () => {};

  connect(getUrl: (signal: AbortSignal) => Promise<string>) {
    const abort = new AbortController();
    let retry: ReturnType<typeof setTimeout> | undefined;
    let heartbeat: ReturnType<typeof setInterval> | undefined;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    let delay = FIRST_DELAY;
    const reset = () => {
      clearTimeout(retry);
      retry = undefined;
      clearTimeout(timeout);
      clearInterval(heartbeat);
      const socket = this.socket;
      this.socket = null;
      socket?.close();
      for (const id of this.peers.keys()) this.remove(id);
      this.refresh(false);
    };
    const reconnect = () => {
      reset();
      if (abort.signal.aborted) return;
      // Everyone in a thread loses its server at once. They should not all return at once.
      const wait = delay * (0.5 + Math.random() / 2);
      retry = setTimeout(() => {
        retry = undefined;
        void start();
      }, wait);
      delay = Math.min(delay * 2, MAX_DELAY);
    };
    const start = async () => {
      try {
        const url = await getUrl(abort.signal);
        if (abort.signal.aborted) return;
        const socket = new WebSocket(url);
        this.socket = socket;
        timeout = setTimeout(reconnect, 12_000);
        socket.onopen = () => {
          if (this.socket !== socket) return;
          this.send(this.presence);
          this.send({ type: "open", thread: this.thread });
          heartbeat = setInterval(() => {
            // Only now is all well. A server can also answer and hang up at once, again and again.
            delay = FIRST_DELAY;
            this.send(this.presence);
          }, HEARTBEAT_MS);
        };
        socket.onmessage = ({ data }) => {
          if (this.socket !== socket || typeof data !== "string") return;
          const result = decode(data);
          if (result._tag === "None") return;
          clearTimeout(timeout);
          this.receive(result.value);
        };
        socket.onclose = () => {
          if (this.socket === socket) reconnect();
        };
      } catch {
        if (!abort.signal.aborted) reconnect();
      }
    };
    this.hurry = () => {
      if (retry !== undefined) {
        clearTimeout(retry);
        retry = undefined;
        delay = FIRST_DELAY;
        void start();
      } else if (this.snapshot.connected) {
        clearTimeout(timeout);
        timeout = setTimeout(reconnect, ANSWER_MS);
        this.send({ type: "open", thread: this.thread });
      }
    };
    void start();
    return () => {
      this.hurry = () => {};
      abort.abort();
      reset();
    };
  }
}
