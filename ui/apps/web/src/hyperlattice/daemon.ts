import { useSyncExternalStore } from "react";
import * as v from "valibot";
import { coalesce } from "./coalesce";
import { Connection } from "./connection";
import {
  type Call,
  type Event,
  GuestMessage,
  HubStatus,
  Invitation,
  type LoopAction,
  type LoopId,
  LoopView,
  Machine,
  type MachineId,
  Pending,
  type PostId,
  type Push,
  Settings,
  Status,
  Subscribed,
  Thread,
  type ThreadId,
  ThreadRequest,
  Worktree,
  type WorktreeId,
} from "./protocol";
import { type Collision, collisionsOf } from "./warnings";

const RETRY_MS = 1000;
/** Working agents change a loop many times a second. */
const LOOPS_MS = 300;
const REFRESH_MS = 100;

export type Link =
  | { kind: "connecting" }
  /** A new object each time views must reload what they built from events. */
  | { kind: "live"; connection: Connection }
  /** It was running and stopped. The app keeps looking for it but does not restart it. */
  | { kind: "stopped" }
  | { kind: "failed"; message: string };

export type Snapshot = {
  link: Link;
  status: Status | null;
  settings: Settings | null;
  /** This one first. */
  machines: ReadonlyMap<MachineId, Machine>;
  /**
   * How often each machine has come online. Its events are not replayed, so views of it must
   * reload when this grows.
   */
  arrivals: ReadonlyMap<MachineId, number>;
  threads: ReadonlyMap<ThreadId, Thread>;
  worktrees: ReadonlyMap<WorktreeId, Worktree>;
  loops: ReadonlyMap<LoopId, LoopView>;
  collisions: ReadonlyMap<ThreadId, readonly Collision[]>;
  /** Posts that wait for approval. */
  inbox: readonly Pending[];
  /** Messages from other people to agents here, which wait for approval. */
  waiting: readonly GuestMessage[];
  /** Threads that others want to start here. */
  requests: readonly ThreadRequest[];
  /** Why the loops and the inbox could not be read. */
  loopsProblem: string | null;
  hub: HubStatus | null;
};

type Listener = () => void;
type EventListener = { machine: MachineId; receive: (event: Event) => void };

function byId<Item extends { id: string }>(items: Item[]): Map<Item["id"], Item> {
  return new Map(items.map((item) => [item.id, item]));
}

/** What the app knows about the daemon, kept current by one subscription. */
class Daemon {
  #snapshot: Snapshot = {
    link: { kind: "connecting" },
    status: null,
    settings: null,
    machines: new Map(),
    arrivals: new Map(),
    threads: new Map(),
    worktrees: new Map(),
    loops: new Map(),
    collisions: new Map(),
    inbox: [],
    waiting: [],
    requests: [],
    loopsProblem: null,
    hub: null,
  };
  #listeners = new Set<Listener>();
  #eventListeners = new Set<EventListener>();
  #retry: ReturnType<typeof setTimeout> | undefined;
  #attempt = 0;
  /** What arrived during each read that has not finished. */
  #reads = new Set<Push[]>();
  #loopsRead = 0;

  #refresh = coalesce(async () => {
    const { link } = this.#snapshot;
    if (link.kind !== "live") return;
    // Without a fresh read the state is wrong, and a new connection starts with one.
    await this.#read(link.connection, link).catch(() => link.connection.close());
  }, REFRESH_MS);

  #refreshLoops = coalesce(async () => {
    const { link } = this.#snapshot;
    if (link.kind === "live") await this.#readLoops(link.connection);
  }, LOOPS_MS);

  getSnapshot = () => this.#snapshot;

  subscribe = (listener: Listener) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  /** Listens to what happens on one machine, this one or a paired one. */
  onEvent(machine: MachineId, receive: (event: Event) => void) {
    const listener = { machine, receive };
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
    const attempt = ++this.#attempt;
    const isCurrent = () => attempt === this.#attempt;
    if (start) this.#update({ link: { kind: "connecting" } });
    let connection: Connection | null = null;
    try {
      connection = await Connection.open({
        start,
        handlers: {
          push: (push) => {
            if (isCurrent()) this.#receive(push);
          },
          closed: () => {
            if (!isCurrent()) return;
            this.#update({ link: { kind: "stopped" } });
            this.#lookAgain();
          },
        },
      });
      // Subscribing before reading makes sure that nothing falls in between.
      await connection.call({ method: "subscribe", params: { after: null } }, Subscribed);
      if (isCurrent()) await this.#read(connection, { kind: "live", connection });
      else connection.close();
    } catch (error) {
      const wasCurrent = isCurrent();
      if (wasCurrent) this.#attempt++;
      connection?.close();
      if (!wasCurrent) return;
      if (start) this.#update({ link: { kind: "failed", message: describe(error) } });
      else this.#lookAgain();
    }
  }

  #lookAgain() {
    clearTimeout(this.#retry);
    this.#retry = setTimeout(() => void this.connect({ start: false }), RETRY_MS);
  }

  /** Reads the current state. A new `link` also makes every view reload. */
  async #read(connection: Connection, link: Link) {
    const missed: Push[] = [];
    this.#reads.add(missed);
    try {
      const [status, settings, machines, threads, worktrees, waiting, requests] = await Promise.all(
        [
          connection.call({ method: "status" }, Status),
          connection.call({ method: "settings" }, Settings),
          connection.call({ method: "machines" }, v.array(Machine)),
          connection.call({ method: "threads" }, v.array(Thread)),
          connection.call({ method: "worktrees" }, v.array(Worktree)),
          connection.call({ method: "waiting" }, v.array(GuestMessage)),
          connection.call({ method: "requests" }, v.array(ThreadRequest)),
          this.#readLoops(connection),
          this.#readHub(connection),
        ],
      );
      this.#update({
        link,
        status,
        settings,
        machines: byId(machines),
        arrivals: this.#arrivalsWith(machines),
        threads: byId(threads),
        worktrees: byId(worktrees),
        waiting,
        requests,
      });
    } finally {
      this.#reads.delete(missed);
    }
    // Each answer is from a different moment. These bring all of them to the latest one.
    for (const push of missed) this.#apply(push);
  }

  async #readLoops(connection: Connection) {
    const read = ++this.#loopsRead;
    let part: Partial<Snapshot>;
    try {
      const [loops, inbox] = await Promise.all([
        connection.call({ method: "loops" }, v.array(LoopView)),
        connection.call({ method: "inbox" }, v.array(Pending)),
      ]);
      part = { loops: byId(loops), collisions: collisionsOf(loops), inbox, loopsProblem: null };
    } catch (error) {
      part = { loopsProblem: describe(error) };
    }
    if (read === this.#loopsRead) this.#update(part);
  }

  async #readHub(connection: Connection) {
    try {
      this.#update({ hub: await connection.call({ method: "hub" }, v.nullable(HubStatus)) });
    } catch {
      // Settings asks again when it opens, and shows the reason there.
      this.#update({ hub: null });
    }
  }

  #receive(push: Push) {
    for (const missed of this.#reads) missed.push(push);
    this.#apply(push);
    if ("event" in push) {
      const here = this.#snapshot.status?.machine.id;
      if (here) this.#emit(here, push.event);
    } else if ("peer_event" in push) {
      this.#emit(push.peer_event.machine, push.peer_event.event);
    }
  }

  #emit(machine: MachineId, event: Event) {
    for (const listener of this.#eventListeners) {
      if (listener.machine === machine) listener.receive(event);
    }
  }

  #apply(push: Push) {
    if ("event" in push) {
      this.#observe(push.event);
    } else if ("peer_event" in push) {
      this.#observe(push.peer_event.event);
    } else if ("machine" in push) {
      const { machine } = push;
      const machines = new Map(this.#snapshot.machines).set(machine.id, machine);
      const arrivals = this.#arrivalsWith([machine]);
      const arrived = arrivals !== this.#snapshot.arrivals;
      this.#update({ machines, arrivals });
      if (arrived) this.#refresh.request();
    } else if ("forgotten" in push) {
      this.#forget(push.forgotten);
    } else if ("waiting" in push) {
      this.#update({ waiting: push.waiting });
    } else if ("requests" in push) {
      this.#update({ requests: push.requests });
      // One that started also changed the settings.
      this.#refresh.request();
    } else if ("loop_changed" in push) {
      this.#refreshLoops.request();
    } else if ("reset" in push) {
      const { link } = this.#snapshot;
      if (link.kind === "live") {
        const { connection } = link;
        void this.#read(connection, { kind: "live", connection }).catch(() => connection.close());
      }
    } else {
      const _exhaustive: never = push;
      return _exhaustive;
    }
  }

  #observe(event: Event) {
    switch (event.type) {
      case "thread":
        this.#update({ threads: new Map(this.#snapshot.threads).set(event.id, event) });
        break;
      case "worktree":
        this.#update({ worktrees: new Map(this.#snapshot.worktrees).set(event.id, event) });
        break;
      case "change":
      case "attribution":
      case "loop":
        break;
      default: {
        const _exhaustive: never = event;
        return _exhaustive;
      }
    }
  }

  /** Counts the machines that were not online until now. */
  #arrivalsWith(machines: Machine[]) {
    const known = this.#snapshot.machines;
    const arrived = machines.filter(({ id, online }) => online && !known.get(id)?.online);
    if (arrived.length === 0) return this.#snapshot.arrivals;
    const arrivals = new Map(this.#snapshot.arrivals);
    for (const { id } of arrived) arrivals.set(id, (arrivals.get(id) ?? 0) + 1);
    return arrivals;
  }

  #forget(machine: MachineId) {
    const { machines, threads, worktrees } = this.#snapshot;
    this.#update({
      machines: new Map([...machines].filter(([id]) => id !== machine)),
      threads: new Map([...threads].filter(([, thread]) => thread.machine !== machine)),
      worktrees: new Map([...worktrees].filter(([, tree]) => tree.machine !== machine)),
    });
  }

  #live() {
    const { link } = this.#snapshot;
    if (link.kind !== "live") throw new Error("The daemon isn't running. Start it and try again.");
    return link.connection;
  }

  /** Asks the daemon something whose answer is not part of the snapshot. */
  async call<Schema extends v.GenericSchema>(call: Call, schema: Schema) {
    return this.#live().call(call, schema);
  }

  async saveSettings(settings: Settings) {
    const connection = this.#live();
    await connection.call({ method: "save_settings", params: settings }, v.null());
    const status = await connection.call({ method: "status" }, Status);
    const machines = new Map(this.#snapshot.machines).set(status.machine.id, status.machine);
    this.#update({ settings, status, machines });
  }

  /** `request` makes a retry of the same change count once. */
  async act(params: { request: string; loop_id: LoopId; action: LoopAction }) {
    const connection = this.#live();
    await connection.call({ method: "act", params }, v.null());
    await this.#readLoops(connection);
  }

  async joinLoop(loop_id: LoopId) {
    const connection = this.#live();
    await connection.call({ method: "join_loop", params: { loop_id } }, v.null());
    await this.#readLoops(connection);
  }

  async trust(loop_id: LoopId, trusted: boolean) {
    const connection = this.#live();
    await connection.call({ method: "trust", params: { loop_id, trusted } }, v.null());
    await this.#readLoops(connection);
  }

  /** Someone may have answered first. Either way the post no longer waits. */
  async decide(post: PostId, approve: boolean) {
    await this.#live().call({ method: "decide", params: { post, approve } }, v.boolean());
    this.#update({ inbox: this.#snapshot.inbox.filter((pending) => pending.post.id !== post) });
  }

  /** Sends a guest's message to the agent, or drops it. */
  async admit(message: string, approve: boolean) {
    await this.#live().call({ method: "admit", params: { message, approve } }, v.null());
  }

  /** Starts a thread that someone else asked for, or refuses it. */
  async answer(id: string, approve: boolean) {
    await this.#live().call({ method: "answer_request", params: { id, approve } }, v.null());
  }

  /** Changes a few settings without losing what the daemon changed meanwhile. */
  async change(change: (settings: Settings) => Partial<Settings>) {
    const settings = await this.#live().call({ method: "settings" }, Settings);
    await this.saveSettings({ ...settings, ...change(settings) });
  }

  async invite() {
    const connection = this.#live();
    const invitation = await connection.call({ method: "invite" }, Invitation);
    this.#update({ settings: await connection.call({ method: "settings" }, Settings) });
    return invitation;
  }

  async join(address: string, code: string) {
    const machine = await this.#live().call({ method: "join", params: { address, code } }, Machine);
    this.#apply({ machine });
    return machine;
  }

  async unpair(machine: MachineId) {
    await this.#live().call({ method: "unpair", params: { machine } }, v.null());
    this.#forget(machine);
  }

  async askHub() {
    const hub = await this.#live().call({ method: "hub" }, v.nullable(HubStatus));
    this.#update({ hub });
  }

  async joinHub(link: string) {
    const hub = await this.#live().call({ method: "join_hub", params: { link } }, HubStatus);
    this.#update({ hub });
  }

  async leaveHub() {
    await this.#live().call({ method: "leave_hub" }, v.null());
    this.#update({ hub: null });
  }
}

export const daemon = new Daemon();

export function useDaemon() {
  return useSyncExternalStore(daemon.subscribe, daemon.getSnapshot);
}

/** Errors from the daemon are written to follow a colon. Here they stand on their own. */
export function describe(error: unknown) {
  const text = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  if (text === "") return "Something went wrong. Try again.";
  const start = text.charAt(0).toUpperCase() + text.slice(1);
  return /[.?]$/.test(start) ? start : `${start}.`;
}
