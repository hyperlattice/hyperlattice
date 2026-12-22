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
type Snapshot = { connected: boolean; peers: readonly LivePeer[] };
type Send = (message: LiveClientMessage) => void;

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
  private snapshot: Snapshot = { connected: false, peers: [] };
  private readonly changes = new Set<() => void>();
  private readonly events = new Set<Listener>();
  private readonly peers = new Map<LivePeerId, LivePeer>();
  private socket: WebSocket | null = null;

  constructor(private readonly thread: ThreadId) {}

  read = () => this.snapshot;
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

  private refresh(connected: boolean) {
    this.snapshot = { connected, peers: [...this.peers.values()] };
    for (const listener of this.changes) listener();
  }

  private receive(message: LiveServerMessage) {
    switch (message.type) {
      case "here":
        this.peers.clear();
        for (const peer of message.peers) {
          if (peer.thread === this.thread) this.peers.set(peer.id, peer);
        }
        break;
      case "peer":
        if (message.peer.thread === this.thread) this.peers.set(message.peer.id, message.peer);
        else if (!this.peers.delete(message.peer.id)) return;
        break;
      case "left":
        if (!this.peers.delete(message.id)) return;
        break;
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
    if (
      message.type === "here" ||
      message.type === "peer" ||
      message.type === "left" ||
      message.type === "typing"
    ) {
      this.refresh(true);
    }
    for (const listener of this.events) listener(message);
  }

  send: Send = (message) => {
    const ws = this.socket;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    if (ws.bufferedAmount > 8192 && (message.type === "move" || message.type === "scroll")) return;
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

  connect(getUrl: (signal: AbortSignal) => Promise<string>) {
    const abort = new AbortController();
    let retry: ReturnType<typeof setTimeout> | undefined;
    let heartbeat: ReturnType<typeof setInterval> | undefined;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    let delay = 600;
    const reset = () => {
      clearTimeout(retry);
      clearTimeout(timeout);
      clearInterval(heartbeat);
      const socket = this.socket;
      this.socket = null;
      socket?.close();
      this.peers.clear();
      this.refresh(false);
    };
    const reconnect = () => {
      reset();
      if (abort.signal.aborted) return;
      retry = setTimeout(start, delay);
      delay = Math.min(delay * 2, 30_000);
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
          const hello = () => this.send(this.presence);
          hello();
          this.send({ type: "open", thread: this.thread });
          heartbeat = setInterval(hello, 20_000);
        };
        socket.onmessage = ({ data }) => {
          if (this.socket !== socket || typeof data !== "string") return;
          const result = decode(data);
          if (result._tag === "None") return;
          clearTimeout(timeout);
          delay = 600;
          this.receive(result.value);
        };
        socket.onclose = () => {
          if (this.socket === socket) reconnect();
        };
      } catch {
        if (!abort.signal.aborted) reconnect();
      }
    };
    void start();
    return () => {
      abort.abort();
      reset();
    };
  }
}
