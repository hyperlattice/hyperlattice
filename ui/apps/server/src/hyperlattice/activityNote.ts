import { type ProjectId, repositoryGroupingKeyOf, type ThreadId } from "@t3tools/contracts";
import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";

import * as ServerConfig from "../config.ts";
import * as ProjectService from "../project/ProjectService.ts";
import { PeopleActivity } from "./activityStore.ts";
import { hasGuest } from "./guestThreads.ts";

/** The repository's activity key, or `null` for a project that has no remote to match others by. */
export const repositoryOf = Effect.fn("hyperlattice.repositoryOf")(function* (id: ProjectId) {
  const project = yield* (yield* ProjectService.ProjectService).getShell(id);
  const identity = Option.getOrUndefined(project)?.repositoryIdentity;
  return identity == null ? null : repositoryGroupingKeyOf(identity);
});

/**
 * A line for an agent whose repository linked people's agents work in right now, and "" otherwise.
 * It carries nothing that those people wrote.
 */
export const makePeopleNote = Effect.gen(function* () {
  const { baseDir } = yield* ServerConfig.ServerConfig;
  const projects = yield* ProjectService.ProjectService;
  const activity = yield* PeopleActivity;
  return (thread: { readonly id: ThreadId; readonly projectId: ProjectId }) =>
    Effect.gen(function* () {
      // A guest's thread has no tools to look with.
      if (hasGuest(baseDir, thread.id)) return "";
      const repository = yield* repositoryOf(thread.projectId);
      if (repository === null) return "";
      const now = yield* Clock.currentTimeMillis;
      const count = activity.in(repository, now).threads.filter((it) => it.state !== "done").length;
      if (count === 0) return "";
      return `[T3 Code: ${count === 1 ? "an agent of someone else is" : `${count} agents of other people are`} working in this repository now. Before you edit files, call \`t3_people_activity\` to see which ones they changed.]`;
    }).pipe(
      Effect.provideService(ProjectService.ProjectService, projects),
      Effect.catchCause(() => Effect.succeed("")),
    );
});
