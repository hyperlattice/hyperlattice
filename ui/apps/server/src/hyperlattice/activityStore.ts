import {
  ACTIVITY_DONE_MS,
  ACTIVITY_REPEAT_MS,
  activityLine,
  type ActivityReport,
  type ActivityThread,
} from "@t3tools/contracts";
import * as Context from "effect/Context";

/** Three missed reports: the app was closed, went offline or is no longer linked with anyone. */
export const ACTIVITY_STALE_MS = 3 * ACTIVITY_REPEAT_MS;

/** Names, titles and paths come from other people's devices, so nothing is kept as it arrived. */
const clean = (thread: ActivityThread): ActivityThread => ({
  ...thread,
  person: activityLine(thread.person, "person") || "Someone",
  device: activityLine(thread.device, "device"),
  title: activityLine(thread.title, "title") || "Untitled",
  agent: activityLine(thread.agent, "agent"),
  model: activityLine(thread.model, "model"),
  branch: thread.branch === null ? null : activityLine(thread.branch, "branch"),
  files: thread.files?.map((file) => activityLine(file, "file")).filter(Boolean) ?? null,
});

/** The last report of the owner's app. Each one replaces the one before, with whoever it named. */
export function makePeopleActivity() {
  let threads: ReadonlyArray<ActivityThread> = [];
  let reportedAt = 0;
  return {
    receive(report: ActivityReport, now: number) {
      threads = report.threads.map(clean);
      reportedAt = now;
    },
    /** What is still current for a repository, by its `repositoryGroupingKeyOf`. */
    in(repository: string, now: number) {
      const current =
        now - reportedAt >= ACTIVITY_STALE_MS
          ? []
          : threads.filter(
              (thread) =>
                thread.repository === repository &&
                (thread.state !== "done" || now - thread.updatedAt < ACTIVITY_DONE_MS),
            );
      return { reportedAt, threads: current };
    },
  };
}

/** One for the whole server. */
export const PeopleActivity = Context.Reference("hyperlattice/PeopleActivity", {
  defaultValue: makePeopleActivity,
});
