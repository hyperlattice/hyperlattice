import { createEnvironmentRpcCommand, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import {
  ACTIVITY_MAX_FILES,
  type EnvironmentId,
  ORCHESTRATION_V2_WS_METHODS,
  type ThreadId,
  WS_METHODS,
} from "@t3tools/contracts";

import { connectionAtomRuntime } from "../../connection/runtime";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import type { Changes, OthersThread } from "./others";

const readRecords = createEnvironmentRpcCommand(connectionAtomRuntime, {
  label: "hyperlattice:activity:checkpoints",
  tag: ORCHESTRATION_V2_WS_METHODS.getThreadProjection,
});
const readStatus = createEnvironmentRpcCommand(connectionAtomRuntime, {
  label: "hyperlattice:activity:status",
  tag: WS_METHODS.vcsRefreshStatus,
});
const quiet = { reportFailure: false, reportDefect: false };

/**
 * What the finished turns of a thread changed: each file once, those of the newest turn first.
 * Reads no messages. `null` if it can't be read.
 */
export async function finishedFiles(environmentId: EnvironmentId, threadId: ThreadId) {
  const result = await runAtomCommand(
    appAtomRegistry,
    readRecords,
    { environmentId, input: { threadId, fields: ["checkpoints"] } },
    quiet,
  );
  if (result._tag !== "Success") return null;
  // Turns change the same files over and over, so a long thread would list them many times.
  const paths = new Set<string>();
  const { checkpoints } = result.value;
  for (let i = checkpoints.length - 1; i >= 0; i--) {
    for (const file of checkpoints[i]!.files) paths.add(file.path);
  }
  return [...paths];
}

/** Uncommitted changes in a checkout: a turn has no checkpoint before it ends. */
export async function uncommittedFiles(environmentId: EnvironmentId, cwd: string) {
  const result = await runAtomCommand(
    appAtomRegistry,
    readStatus,
    { environmentId, input: { cwd, localOnly: true } },
    quiet,
  );
  if (result._tag !== "Success" || "omitted" in result.value) return null;
  return result.value.workingTree.files.map((file) => file.path);
}

/** A checkpoint is written just after its turn ends. */
const SETTLES = 90_000;
/** Each read costs the other device a query or a `git status`. */
const MAX_READS = 12;
// Keep only a few full checkpoint responses in flight, even on the first refresh.
const CONCURRENT_READS = 3;
/** Any thread that starts or stops asks for all of them again, so they come in bursts. */
const MIN_AGE = 15_000;

type Known = {
  readAt: number;
  stamp: string;
  /** Whether the checkpoints could be read. */
  read: boolean;
  /** Every path, kept only while a turn runs: only then are they added to a new `git status`. */
  finished: readonly string[] | null;
  changes: Changes | null;
};
type Read = {
  finished: typeof finishedFiles;
  uncommitted: typeof uncommittedFiles;
};

/** Unknown, not none, if neither could be read. */
function changesOf(
  uncommitted: readonly string[] | null,
  finished: readonly string[] | null,
): Changes | null {
  if (uncommitted === null && finished === null) return null;
  const all = new Set(uncommitted);
  for (const file of finished ?? []) all.add(file);
  const files: string[] = [];
  for (const file of all) {
    if (files.length === ACTIVITY_MAX_FILES) break;
    files.push(file);
  }
  return { files, more: all.size - files.length };
}

/** Remembers what others changed, and asks again only for threads that may have changed more. */
export function makeChangeReader(
  read: Read = { finished: finishedFiles, uncommitted: uncommittedFiles },
) {
  let known = new Map<string, Known>();
  let generation = 0;

  /** Without `ask`, it only tells what is known, and other devices have nothing to do. */
  async function refresh(threads: readonly OthersThread[], now: number, ask = true) {
    const current = ++generation;
    const folders = new Map<string, Promise<readonly string[] | null>>();
    const folder = ({ environment, folder: cwd }: OthersThread) => {
      const key = `${environment}/${cwd}`;
      const pending = folders.get(key) ?? read.uncommitted(environment, cwd);
      folders.set(key, pending);
      return pending;
    };
    const next = new Map<string, Known>();
    const waiting: Array<() => Promise<void>> = [];
    const readAt = ({ key }: OthersThread) => known.get(key)?.readAt ?? 0;
    const ordered = ask ? threads.toSorted((a, b) => readAt(a) - readAt(b)) : threads;
    for (const thread of ordered) {
      const before = known.get(thread.key);
      if (before) next.set(thread.key, before);
      if (!ask || waiting.length === MAX_READS) continue;
      const done = thread.state === "done";
      const stamp = done
        ? `done ${thread.run} ${thread.updatedAt}`
        : `active ${thread.run} ${thread.folder}`;
      const same = before?.stamp === stamp;
      if (same && now - before.readAt < MIN_AGE) continue;
      const kept = same && before.read;
      if (kept && done && now - thread.updatedAt >= SETTLES) continue;
      waiting.push(async () => {
        const [finished, uncommitted] = await Promise.all([
          kept && !done ? before.finished : read.finished(thread.environment, thread.thread),
          done ? null : folder(thread),
        ]);
        next.set(thread.key, {
          readAt: now,
          stamp,
          read: finished !== null,
          finished: done ? null : finished,
          changes: changesOf(uncommitted, finished),
        });
      });
    }
    const jobs = waiting.values();
    const worker = async () => {
      for (const job of jobs) {
        if (current !== generation) return;
        await job();
      }
    };
    await Promise.all(Array.from({ length: Math.min(waiting.length, CONCURRENT_READS) }, worker));
    if (current === generation) known = next;
    const result = new Map<string, Changes>();
    for (const [key, { changes }] of known) if (changes) result.set(key, changes);
    return result;
  }
  return refresh;
}
