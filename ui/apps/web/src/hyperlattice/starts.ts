import { ThreadId as UiThreadId } from "@t3tools/contracts";
import * as v from "valibot";

import type { Conversation } from "./chats";
import { daemon, describe } from "./daemon";
import {
  Beginning,
  MachineId,
  type NewThread,
  type Thread,
  ThreadId,
  Tool,
  WorktreeId,
} from "./protocol";

const KEY = "hyperlattice:starts:v1";
const ASK_MS = 1500;

/** A thread that was asked for here and has no session log yet. */
const Start = v.object({
  /** The interface's own ID, which the thread keeps in this app. */
  id: ThreadId,
  machine: MachineId,
  worktree: WorktreeId,
  agent: Tool,
  model: v.nullable(v.string()),
  title: v.string(),
  text: v.string(),
  messageId: v.string(),
  at: v.string(),
  now: Beginning,
});
export type Start = v.InferOutput<typeof Start>;

const Stored = v.object({
  starts: v.array(Start),
  /** What this app calls the sessions it started, by their own ID. */
  names: v.record(v.string(), v.object({ id: v.string(), messageId: v.string() })),
});

function load(): v.InferOutput<typeof Stored> {
  try {
    const stored = v.safeParse(Stored, JSON.parse(localStorage.getItem(KEY) ?? "null"));
    if (stored.success) return stored.output;
  } catch {
    // Nothing usable was kept.
  }
  return { starts: [], names: {} };
}

let state = load();
const listeners = new Set<() => void>();

function update(next: typeof state) {
  state = next;
  localStorage.setItem(KEY, JSON.stringify(state));
  for (const listener of listeners) listener();
}

export function watchStarts(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export const uiIdOf = (thread: ThreadId) => UiThreadId.make(state.names[thread]?.id ?? thread);

/** The session behind one of the interface's thread IDs. */
export function sessionOf(id: string): string {
  return Object.entries(state.names).find(([, name]) => name.id === id)?.[0] ?? id;
}

const startOf = (thread: ThreadId) => state.starts.find(({ id }) => id === thread);

export const modelOf = (thread: ThreadId) => startOf(thread)?.model ?? null;

export const firstMessageOf = (thread: ThreadId) =>
  startOf(thread)?.messageId ?? state.names[thread]?.messageId;

function settle(id: ThreadId, now: Beginning) {
  update({
    names:
      now.state === "started"
        ? {
            ...state.names,
            [now.thread]: { id, messageId: startOf(id)?.messageId ?? `${now.thread}:first` },
          }
        : state.names,
    starts: state.starts.map((start) => (start.id === id ? { ...start, now } : start)),
  });
}

/** Threads that are not there yet, as if they were. */
export function startingOn(machine: MachineId): Thread[] {
  const { threads, worktrees } = daemon.getSnapshot();
  return state.starts.flatMap((start) => {
    const { now } = start;
    if (start.machine !== machine || (now.state === "started" && threads.has(now.thread)))
      return [];
    const over = now.state === "declined" || now.state === "failed";
    return [
      {
        id: start.id,
        machine,
        tool: start.agent,
        agent: null,
        title: start.title,
        state: over ? "idle" : "working",
        cwd: worktrees.get(start.worktree)?.path ?? null,
        worktrees: [start.worktree],
        updated_at: start.at,
      },
    ];
  });
}

/** The chat of a thread that is not there yet: the request, and how it goes. */
export function startingChat(thread: ThreadId): Conversation | null {
  const start = startOf(thread);
  if (!start) return null;
  const machine = daemon.getSnapshot().machines.get(start.machine);
  const device = machine?.name ?? "the other device";
  const who = machine?.owner ?? device;
  const { now } = start;
  const over = now.state === "declined" || now.state === "failed";
  let text = `Starting on ${device}`;
  if (now.state === "waiting") text = `Waiting for ${who} to allow this on ${device}`;
  else if (now.state === "declined") text = `${who} declined this`;
  else if (now.state === "failed") text = describe(now.problem);
  return {
    version: now.state,
    turns: [{ seq: 0, at: start.at, until: start.at, model: start.model }],
    items: [
      { kind: "user", seq: 0, text: start.text },
      { kind: "note", seq: 1, text, failed: over },
    ],
    earlier: false,
    open: false,
    viewers: [],
    waiting: [],
    reach: "none",
    sending: false,
    problem: null,
  };
}

/** Asks the thread's machine to start it. Throws if that is refused at once. */
export async function start(
  thread: Omit<Start, "now">,
  { freedom, open }: Pick<NewThread, "freedom" | "open">,
) {
  const { id, machine, worktree, agent, model, text } = thread;
  const params = { machine, thread: { id, worktree, agent, model, freedom, open, text } };
  const now = await daemon.call({ method: "begin", params }, Beginning);
  update({ ...state, starts: [...state.starts.filter((s) => s.id !== id), { ...thread, now }] });
  follow();
}

export function forgetStart(id: string) {
  update({ ...state, starts: state.starts.filter((start) => start.id !== id) });
}

let timer: ReturnType<typeof setTimeout> | undefined;

/** Asks how the unfinished ones are doing until none are left. */
function follow() {
  clearTimeout(timer);
  const open = state.starts.filter(
    ({ now }) => now.state === "waiting" || now.state === "starting",
  );
  if (open.length === 0) return;
  timer = setTimeout(async () => {
    await Promise.all(
      open.map(async ({ id, machine, now }) => {
        const online = daemon.getSnapshot().machines.get(machine)?.online;
        if (daemon.getSnapshot().link.kind !== "live" || !online) return;
        try {
          const call = { method: "begun", params: { machine, id } } as const;
          const next = await daemon.call(call, Beginning);
          if (next.state !== now.state) settle(id, next);
        } catch (error) {
          // It forgot the request, for example because it restarted.
          if (/gone/.test(describe(error)))
            settle(id, { state: "failed", problem: describe(error) });
        }
      }),
    );
    follow();
  }, ASK_MS);
}
follow();
