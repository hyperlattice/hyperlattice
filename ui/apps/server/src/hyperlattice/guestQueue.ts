/** Guests' messages that wait in a queue don't start once the owner takes the AI or the project back. */
import { CommandId, type MessageId, type ProjectId, ThreadId } from "@t3tools/contracts";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Matches guest.ts.
import { randomUUID } from "node:crypto";
import * as Effect from "effect/Effect";

import { ServerConfig } from "../config.ts";
import { queuedRunModelSelection } from "../orchestration-v2/Orchestrator.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import { ServerRuntimeStartup } from "../serverRuntimeStartup.ts";
import { sharedProjects } from "./guest.ts";
import { forgetMessages, guestMessages } from "./guestMessages.ts";
import { sharedAi } from "./sharedAi.ts";

/** By then a message that isn't waiting or running never will be. */
const SETTLED_MS = 60 * 60 * 1000;

/** Cancels what may not run any more. Says whether it could look at everything. */
export const cancelWithdrawn = Effect.gen(function* () {
  const { baseDir } = yield* ServerConfig;
  const threads = yield* ThreadManagementService.ThreadManagementService;
  const notes = guestMessages(baseDir);
  const projects = sharedProjects(baseDir);
  const settled: string[] = [];
  let complete = true;
  for (const id of new Set([...notes.values()].map((note) => note.thread))) {
    yield* Effect.gen(function* () {
      const threadId = ThreadId.make(id);
      const mine = [...notes].filter(([, note]) => note.thread === id);
      const old = mine.filter(([, note]) => Date.now() - note.at > SETTLED_MS).map(([key]) => key);
      const shell = yield* threads.getThreadShell(threadId);
      if (shell === null) return void settled.push(...old);
      const { thread, runs } = yield* threads.getThreadRecords(threadId, ["runs"], {
        runStatuses: ["queued", "preparing", "starting", "running", "waiting"],
      });
      const live = new Set<string>(runs.map((run) => run.userMessageId));
      settled.push(...old.filter((message) => !live.has(message)));
      const waiting = runs.filter(
        (run) => run.status === "queued" && notes.has(run.userMessageId),
      );
      if (waiting.length === 0) return;
      const messages = yield* threads.getMessagesById(
        threadId,
        waiting.map((run): MessageId => run.userMessageId),
      );
      for (const run of waiting) {
        const link = notes.get(run.userMessageId)?.link ?? "";
        const { instanceId } = queuedRunModelSelection(
          { thread, messages: [...messages.values()] },
          run,
        );
        if (projects.has(thread.projectId as ProjectId) && sharedAi(baseDir, link).has(instanceId))
          continue;
        yield* threads.dispatch({
          type: "queued-run.cancel",
          commandId: CommandId.make(`guest-ai:${randomUUID()}`),
          threadId,
          runId: run.id,
        });
      }
    }).pipe(
      Effect.catchCause((cause) => {
        complete = false;
        return Effect.logWarning("A guest's waiting messages could not be checked", {
          threadId: id,
          cause,
        });
      }),
    );
  }
  yield* Effect.sync(() => forgetMessages(baseDir, settled));
  return complete;
});

/** Looks when the server starts, and within a second of every change to what guests may use. */
export const watch = Effect.gen(function* () {
  const { baseDir } = yield* ServerConfig;
  const startup = yield* ServerRuntimeStartup;
  const context = yield* Effect.context<
    ServerConfig | ThreadManagementService.ThreadManagementService
  >();
  const current = () => {
    const links = new Set([...guestMessages(baseDir).values()].map((note) => note.link));
    return JSON.stringify([
      [...sharedProjects(baseDir)],
      [...links].sort().map((link) => [link, ...sharedAi(baseDir, link)]),
    ]);
  };
  let seen: string | null = null;
  yield* Effect.gen(function* () {
    if (guestMessages(baseDir).size === 0) return;
    const now = current();
    if (now === seen) return;
    const complete = yield* startup.enqueueCommand(Effect.provide(cancelWithdrawn, context));
    if (complete) seen = now;
  }).pipe(
    Effect.catchCause((cause) =>
      Effect.logWarning("Guests' waiting messages could not be checked", { cause }).pipe(
        Effect.andThen(Effect.sleep("1 minute")),
      ),
    ),
    Effect.andThen(Effect.sleep("1 second")),
    Effect.forever,
    Effect.forkScoped,
  );
});
