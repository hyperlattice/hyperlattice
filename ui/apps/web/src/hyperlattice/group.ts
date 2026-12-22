import { useState } from "react";

import { type daemon as Daemon, describe } from "./daemon";
import type { Machine, MachineId, Tool, WorktreeId } from "./protocol";

type Snapshot = ReturnType<typeof Daemon.getSnapshot>;

/** Someone in the group, with the devices they use. */
export type Person = {
  key: string;
  /** What others call them. */
  name: string;
  you: boolean;
  machines: Machine[];
  online: boolean;
  /** Threads that are working right now. */
  working: number;
  /** What they asked for that waits for your answer. */
  asks: number;
};

export const nameOf = (machine: Machine | undefined) =>
  machine ? (machine.owner ?? machine.name) : "Someone";

export const TOOL_NAMES = {
  t3_code: "T3 Code",
  claude_code: "Claude",
  codex: "Codex",
  cursor: "Cursor",
  devin: "Devin",
  pi: "Pi",
} satisfies Record<Tool, string>;

/** Everyone, with you first and then whoever is online. */
export function peopleOf(snapshot: Snapshot): Person[] {
  const { machines, threads, status, requests, waiting } = snapshot;
  const here = status?.machine.id;
  const you = here && machines.get(here);
  const people = new Map<string, Person>();
  // This machine first, so that your other devices join it.
  const ordered = [...machines.values()].sort(
    (a, b) => Number(b.id === here) - Number(a.id === here) || a.name.localeCompare(b.name),
  );
  for (const machine of ordered) {
    const mine = machine.id === here || (!!you && !!you.owner && you.owner === machine.owner);
    const key = mine ? "you" : (machine.owner?.trim().toLowerCase() ?? machine.id);
    const person = people.get(key) ?? {
      key,
      name: nameOf(machine),
      you: mine,
      machines: [],
      online: false,
      working: 0,
      asks: 0,
    };
    person.machines.push(machine);
    person.online ||= machine.online;
    person.working += workingOn(machine.id, threads.values());
    person.asks += [...requests, ...waiting].filter((ask) => ask.machine === machine.id).length;
    people.set(key, person);
  }
  return [...people.values()].sort(
    (a, b) =>
      Number(b.you) - Number(a.you) ||
      Number(b.online) - Number(a.online) ||
      a.name.localeCompare(b.name),
  );
}

export function workingOn(
  machine: MachineId,
  threads: Iterable<{ machine: MachineId; state: string }>,
) {
  let count = 0;
  for (const thread of threads) {
    if (thread.machine === machine && thread.state === "working") count++;
  }
  return count;
}

export const isShared = (snapshot: Snapshot, worktrees: readonly WorktreeId[]) =>
  worktrees.some((id) => (snapshot.settings?.sharing[id] ?? "off") !== "off");

/** Runs something a button asked for, and keeps what went wrong. */
export function useAction() {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setProblem(null);
    try {
      await action();
      return true;
    } catch (error) {
      setProblem(describe(error));
      return false;
    } finally {
      setBusy(false);
    }
  };
  return { busy, problem, run };
}
