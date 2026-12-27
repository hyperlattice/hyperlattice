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

/** What the finished turns of a thread changed. Reads no messages. `null` if it can't be read. */
export async function finishedFiles(environmentId: EnvironmentId, threadId: ThreadId) {
  const result = await runAtomCommand(
    appAtomRegistry,
    readRecords,
    { environmentId, input: { threadId, fields: ["checkpoints"] } },
    quiet,
  );
  if (result._tag !== "Success") return null;
  return result.value.checkpoints
    .toReversed()
    .flatMap(({ files }) => files.map((file) => file.path));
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

type Known = {
  readAt: number;
  stamp: string;
  finished: readonly string[] | null;
  changes: Changes | null;
};
type Read = {
  finished: typeof finishedFiles;
  uncommitted: typeof uncommittedFiles;
};

/** Remembers what others changed, and asks again only for threads that may have changed more. */
export function makeChangeReader(
  read: Read = { finished: finishedFiles, uncommitted: uncommittedFiles },
) {
  let known = new Map<string, Known>();

  async function refresh(threads: readonly OthersThread[], now: number) {
    const folders = new Map<string, Promise<readonly string[] | null>>();
    const folder = ({ environment, folder: cwd }: OthersThread) => {
      const key = `${environment}/${cwd}`;
      const pending = folders.get(key) ?? read.uncommitted(environment, cwd);
      folders.set(key, pending);
      return pending;
    };
    const next = new Map<string, Known>();
    let reads = 0;
    const waiting: Promise<void>[] = [];
    const readAt = ({ key }: OthersThread) => known.get(key)?.readAt ?? 0;
    for (const thread of threads.toSorted((a, b) => readAt(a) - readAt(b))) {
      const before = known.get(thread.key);
      if (before) next.set(thread.key, before);
      const done = thread.state === "done";
      const stamp = done ? `${thread.run} ${thread.updatedAt}` : `${thread.run}`;
      const same = before?.stamp === stamp && before.finished !== null;
      if (same && done && now - thread.updatedAt >= SETTLES) continue;
      if (++reads > MAX_READS) continue;
      waiting.push(
        (async () => {
          const [finished, uncommitted] = await Promise.all([
            same && !done ? before.finished : read.finished(thread.environment, thread.thread),
            done ? [] : folder(thread),
          ]);
          const all =
            finished === null && uncommitted === null
              ? null
              : [...new Set([...(uncommitted ?? []), ...(finished ?? [])])];
          next.set(thread.key, {
            readAt: now,
            stamp,
            // A shorter union proves checkpoints repeat paths. Checkout changes can disappear.
            finished:
              finished && all && all.length < finished.length ? [...new Set(finished)] : finished,
            changes: all && {
              files: all.slice(0, ACTIVITY_MAX_FILES),
              more: Math.max(0, all.length - ACTIVITY_MAX_FILES),
            },
          });
        })(),
      );
    }
    await Promise.all(waiting);
    known = next;
    return new Map(
      [...known].flatMap(([key, { changes }]) => (changes ? [[key, changes] as const] : [])),
    );
  }
  return refresh;
}
