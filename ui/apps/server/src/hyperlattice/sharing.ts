/** Which threads each guest sees. Only the owner chooses, and the daemon writes it down. */
import {
  type OrchestrationV2ThreadShell,
  ProjectShare,
  seesThread,
  type ShareableThread,
  type Shares,
  ThreadId,
} from "@t3tools/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Read on every request, so it must not wait for a fiber.
import * as NodeFS from "node:fs";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- See above.
import * as NodePath from "node:path";

import type { ThreadManagementService } from "../orchestration-v2/ThreadManagementService.ts";

export const SHARING = "sharing.json";

const decode = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Record(Schema.String, Schema.Record(Schema.String, ProjectShare))),
);

/** What every guest sees, by the ID of their link. Nothing, unless the daemon says otherwise. */
export const sharing = (baseDir: string): Readonly<Record<string, Shares>> => {
  try {
    const text = NodeFS.readFileSync(NodePath.join(baseDir, SHARING), "utf8");
    return Option.getOrElse(decode(text), () => ({}));
  } catch {
    return {};
  }
};

export const sharesOf = (baseDir: string, link: string): Shares => {
  const all = sharing(baseDir);
  return Object.hasOwn(all, link) ? (all[link] ?? {}) : {};
};

export const shareable = (
  thread: Pick<OrchestrationV2ThreadShell, "id" | "projectId" | "createdAt" | "lineage">,
): ShareableThread => ({
  id: thread.id,
  project: thread.projectId,
  created: DateTime.toEpochMillis(thread.createdAt),
  parent: thread.lineage.parentThreadId,
});

/** A thread and those it came from, the thread itself first. */
export type Family = readonly [ShareableThread, ...ShareableThread[]];

const DEEPEST = 32;

export const familyOf = Effect.fnUntraced(function* (
  threads: Pick<ThreadManagementService["Service"], "getThreadShell">,
  thread: Parameters<typeof shareable>[0],
) {
  const family: [ShareableThread, ...ShareableThread[]] = [shareable(thread)];
  let next = family[0].parent;
  while (next !== null && family.length < DEEPEST && family.every(({ id }) => id !== next)) {
    const parent = yield* threads
      .getThreadShell(ThreadId.make(next))
      .pipe(Effect.orElseSucceed(() => null));
    if (parent === null) break;
    family.push(shareable(parent));
    next = parent.lineage.parentThreadId;
  }
  return family as Family;
});

export const sees = (shares: Shares, family: Family) =>
  seesThread(shares, family[0], (id) => family.find((thread) => thread.id === id));

/** The guests who see a thread. */
export const audience = (baseDir: string, family: Family): ReadonlySet<string> =>
  new Set(
    Object.entries(sharing(baseDir)).flatMap(([link, shares]) =>
      sees(shares, family) ? [link] : [],
    ),
  );
