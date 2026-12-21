import { useSyncExternalStore } from "react";
import * as v from "valibot";
import { Connection } from "./connection";
import {
  type Cursor,
  type Event,
  Settings,
  Status,
  Subscribed,
  Thread,
  type ThreadId,
  Worktree,
  type WorktreeId,
} from "./protocol";

const RETRY_MS = 1000;

export type Link =
  | { kind: "connecting" }
  | { kind: "live"; connection: Connection }
  /** It was running and stopped. The app keeps looking for it but does not restart it. */
  | { kind: "stopped" }
  | { kind: "failed"; message: string };

export type Snapshot = {
  link: Link;
  status: Status | null;
  settings: Settings | null;
  threads: ReadonlyMap<ThreadId, Thread>;
  worktrees: ReadonlyMap<WorktreeId, Worktree>;
};

type Listener = () => void;
type EventListener = (event: Event) => void;

/** What the app knows about the daemon, kept current by one subscription. */
class Daemon {
  #snapshot: Snapshot = {
    link: { kind: "connecting" },
    status: null,
    settings: null,
    threads: new Map(),
    worktrees: new Map(),
  };
  #listeners = new Set<Listener>();
  #eventListeners = new Set<EventListener>();
  #retry: ReturnType<typeof setTimeout> | undefined;

  getSnapshot = () => this.#snapshot;

  subscribe = (listener: Listener) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  onEvent(listener: EventListener) {
    this.#eventListeners.add(listener);
    return () => {
      this.#eventListeners.delete(listener);
    };
  }

  #update(part: Partial<Snapshot>) {
    this.#snapshot = { ...this.#snapshot, ...part };
    for (const listener of this.#listeners) listener();
  }

  /** Attaches to the daemon. With `start`, starts it if it is not running. */
  async connect({ start }: { start: boolean }) {
    clearTimeout(this.#retry);
    if (start) this.#update({ link: { kind: "connecting" } });
    try {
      const connection: Connection = await Connection.open({
        start,
        handlers: {
          event: (event) => this.#apply(event),
          reset: (cursor) => void this.#load(connection, cursor),
          closed: () => {
            this.#update({ link: { kind: "stopped" } });
            this.#lookAgain();
          },
        },
      });
      await this.#load(connection, null);
    } catch (error) {
      if (start) {
        this.#update({ link: { kind: "failed", message: describe(error) } });
      } else {
        this.#lookAgain();
      }
    }
  }

  #lookAgain() {
    clearTimeout(this.#retry);
    this.#retry = setTimeout(() => void this.connect({ start: false }), RETRY_MS);
  }

  /** Subscribes, then reads the current state, so that nothing falls in between. */
  async #load(connection: Connection, after: Cursor | null) {
    if (!after) {
      await connection.call({ method: "subscribe", params: { after } }, Subscribed);
    }
    const [status, settings, threads, worktrees] = await Promise.all([
      connection.call({ method: "status" }, Status),
      connection.call({ method: "settings" }, Settings),
      connection.call({ method: "threads" }, v.array(Thread)),
      connection.call({ method: "worktrees" }, v.array(Worktree)),
    ]);
    this.#update({
      // A new object, so that views reload what they built from events.
      link: { kind: "live", connection },
      status,
      settings,
      threads: new Map(threads.map((thread) => [thread.id, thread])),
      worktrees: new Map(worktrees.map((tree) => [tree.id, tree])),
    });
  }

  #apply(event: Event) {
    switch (event.type) {
      case "thread": {
        const threads = new Map(this.#snapshot.threads).set(event.id, event);
        this.#update({ threads });
        break;
      }
      case "worktree": {
        const worktrees = new Map(this.#snapshot.worktrees).set(event.id, event);
        this.#update({ worktrees });
        break;
      }
      case "change":
      case "attribution":
      case "loop":
        break;
      default: {
        const _exhaustive: never = event;
        return _exhaustive;
      }
    }
    for (const listener of this.#eventListeners) listener(event);
  }

  async saveSettings(settings: Settings) {
    const { link } = this.#snapshot;
    if (link.kind !== "live") throw new Error("The daemon is not running.");
    await link.connection.call({ method: "save_settings", params: settings }, v.null());
    this.#update({
      settings,
      status: await link.connection.call({ method: "status" }, Status),
    });
  }
}

export const daemon = new Daemon();

export function useDaemon() {
  return useSyncExternalStore(daemon.subscribe, daemon.getSnapshot);
}

export function describe(error: unknown) {
  if (error instanceof Error) return error.message;
  return typeof error === "string" ? error : "Something went wrong.";
}
