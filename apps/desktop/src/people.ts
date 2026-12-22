import type { Snapshot } from "./daemon";
import { threadLabel, TOOL_NAMES } from "./format";
import type { Machine, MachineId, ThreadId } from "./protocol";

export function isHere(snapshot: Snapshot, machine: MachineId) {
  return snapshot.status?.machine.id === machine;
}

/** What to call whoever uses a machine. */
export function personOf(machine: Machine | undefined) {
  return machine?.owner ?? machine?.name ?? "someone";
}

/** Members of a loop see each other's digests even when no files are shared. */
function digestTitle(id: ThreadId, snapshot: Snapshot) {
  for (const { digests } of snapshot.loops.values()) {
    const digest = digests.find((digest) => digest.thread === id);
    if (digest) return digest.title;
  }
  return null;
}

/** Names a thread in a list, such as `Codex: Fix sign-in (Ana)`. */
export function threadName(id: ThreadId, snapshot: Snapshot) {
  const thread = snapshot.threads.get(id);
  if (!thread) return digestTitle(id, snapshot) ?? "A thread you can't see";
  const label = threadLabel(thread);
  return isHere(snapshot, thread.machine)
    ? label
    : `${label} (${personOf(snapshot.machines.get(thread.machine))})`;
}

/** Names a thread in a sentence, such as `Ana's Codex thread “Fix sign-in”`. */
export function threadPhrase(id: ThreadId, snapshot: Snapshot) {
  const thread = snapshot.threads.get(id);
  if (!thread) {
    const title = digestTitle(id, snapshot);
    return title === null ? "a thread you can't see" : `another person's thread “${title}”`;
  }
  const whose = isHere(snapshot, thread.machine)
    ? "your"
    : `${personOf(snapshot.machines.get(thread.machine))}'s`;
  return `${whose} ${TOOL_NAMES[thread.tool]} thread “${thread.title}”`;
}
