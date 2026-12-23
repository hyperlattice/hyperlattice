/** Guests' messages don't start, and stop running, once the owner takes the AI or the project back or pauses sharing. */
import { CommandId, type MessageId, ThreadId } from "@t3tools/contracts";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Matches guest.ts.
import { randomUUID } from "node:crypto";
import * as Effect from "effect/Effect";

import { ServerConfig } from "../config.ts";
import { queuedRunModelSelection } from "../orchestration-v2/Orchestrator.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import { ServerRuntimeStartup } from "../serverRuntimeStartup.ts";
import { forgetMessages, guestMessages } from "./guestMessages.ts";
import { sharedAi } from "./sharedAi.ts";
import { familyOf, sees, sharesOf, sharing } from "./sharing.ts";

/** By then a message that isn't waiting or running never will be. */
const SETTLED_MS = 60 * 60 * 1000;

/** Cancels or stops what may not run any more. Says whether it could look at everything. */
export const cancelWithdrawn = Effect.gen(function* () {
  const { baseDir } = yield* ServerConfig;
  const threads = yield* ThreadManagementService.ThreadManagementService;
  const notes = guestMessages(baseDir);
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
      // Those that wait come first, or stopping one would start the next.
      const guests = runs
        .filter((run) => notes.has(run.userMessageId))
        .sort((a, b) => Number(b.status === "queued") - Number(a.status === "queued"));
      if (guests.length === 0) return;
      const family = yield* familyOf(threads, shell);
      const messages = yield* threads.getMessagesById(
        threadId,
        guests.map((run): MessageId => run.userMessageId),
      );
      for (const run of guests) {
        const link = notes.get(run.userMessageId)?.link ?? "";
        const queued = run.status === "queued";
        const { instanceId } = queued
          ? queuedRunModelSelection({ thread, messages: [...messages.values()] }, run)
          : run.modelSelection;
        if (sees(sharesOf(baseDir, link), family) && sharedAi(baseDir, link).has(instanceId))
          continue;
        yield* threads.dispatch({
          type: queued ? "queued-run.cancel" : "run.interrupt",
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
      sharing(baseDir),
      [...links].sort().map((link) => [link, ...sharedAi(baseDir, link)]),
    ]);
  };
  let seen: string | null = null;
  yield* Effect.gen(function* () {
    if (guestMessages(baseDir).size === 0) return;
    const now = current();
    if (now === seen) return;
    // A file that can't be read for a moment looks like nothing is shared.
    yield* Effect.sleep("250 millis");
    if (current() !== now) return;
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
