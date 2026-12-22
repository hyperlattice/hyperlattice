import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";

import { repositoryOf } from "../../../hyperlattice/activityNote.ts";
import { PeopleActivity } from "../../../hyperlattice/activityStore.ts";
import * as ProjectService from "../../../project/ProjectService.ts";
import * as VcsStatusBroadcaster from "../../../vcs/VcsStatusBroadcaster.ts";
import * as McpToolAccess from "../../McpToolAccess.ts";
import { readThread, unavailable } from "../../threadAccess.ts";
import { describeActivity } from "./describe.ts";
import { PeopleToolkit } from "./tools.ts";

const handlers = {
  t3_people_activity: McpToolAccess.readsAsCaller(({ path }) =>
    Effect.gen(function* () {
      const activity = yield* PeopleActivity;
      const {
        projection: { thread, checkpoints },
      } = yield* readThread(undefined, ["checkpoints"]);
      const repository = yield* repositoryOf(thread.projectId).pipe(Effect.mapError(unavailable));
      if (repository === null) {
        return {
          note: "This project has no Git remote, so it can't be matched with other people's copies.",
          threads: [],
        };
      }
      const now = yield* Clock.currentTimeMillis;
      const report = activity.in(repository, now);
      if (report.threads.length === 0 || path !== undefined) {
        return describeActivity({ ...report, yours: [], path, now });
      }
      const project = yield* (yield* ProjectService.ProjectService)
        .getShell(thread.projectId)
        .pipe(Effect.mapError(unavailable));
      const folder = thread.worktreePath ?? Option.getOrUndefined(project)?.workspaceRoot;
      // The turn under way has no checkpoint yet.
      const uncommitted =
        folder === undefined
          ? []
          : yield* (yield* VcsStatusBroadcaster.VcsStatusBroadcaster)
              .refreshLocalStatus(folder)
              .pipe(
                Effect.map((status) => status.workingTree.files),
                Effect.orElseSucceed(() => []),
              );
      const yours = [...uncommitted, ...checkpoints.flatMap(({ files }) => files)];
      return describeActivity({ ...report, yours: yours.map((file) => file.path), path, now });
    }),
  ),
} satisfies McpToolAccess.Handlers<typeof PeopleToolkit.tools>;

export const layer = McpToolAccess.toLayer(PeopleToolkit, handlers);
