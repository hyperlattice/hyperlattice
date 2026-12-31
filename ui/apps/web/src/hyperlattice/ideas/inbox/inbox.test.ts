import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { describe, expect, it } from "vite-plus/test";

import {
  classifyInboxThread,
  groupInboxThreads,
  inboxThreads,
  inboxWaitingCount,
} from "./inbox";

const VISITED = "2026-12-30T10:00:00.000Z";
const FINISHED = "2026-12-30T11:00:00.000Z";
const SEEN = "2026-12-30T12:00:00.000Z";

const thread = (title: string, rest: Record<string, unknown> = {}) =>
  ({
    environmentId: "here",
    id: title,
    projectId: "app",
    title,
    runtime: null,
    latestRun: null,
    updatedAt: FINISHED,
    archivedAt: null,
    deletedAt: null,
    settledAt: null,
    lastVisitedAt: VISITED,
    hasPendingApprovals: false,
    hasPendingUserInput: false,
    pendingSubagentRequest: null,
    pendingGuestMessageCount: 0,
    hasActionableProposedPlan: false,
    interactionMode: "default",
    pendingBackgroundTasks: [],
    lineage: { parentThreadId: null, relationshipToParent: null },
    ...rest,
  }) as unknown as EnvironmentThreadShell;

const finished = (completedAt: string, status = "completed") => ({
  latestRun: { runId: "run", status, startedAt: VISITED, completedAt },
  runtime: null,
});

describe("classifyInboxThread", () => {
  it("puts questions, approvals, and guest requests in needs-input", () => {
    expect(classifyInboxThread(thread("Ask", { hasPendingUserInput: true }))).toBe("needs-input");
    expect(classifyInboxThread(thread("Approve", { hasPendingApprovals: true }))).toBe(
      "needs-input",
    );
    expect(classifyInboxThread(thread("Guest", { pendingGuestMessageCount: 1 }))).toBe(
      "needs-input",
    );
    expect(classifyInboxThread(thread("Subagent", { pendingSubagentRequest: "user_input" }))).toBe(
      "needs-input",
    );
  });

  it("puts unseen finished work in to-review", () => {
    expect(classifyInboxThread(thread("Rotate the webhook", finished(FINISHED)))).toBe("to-review");
    expect(classifyInboxThread(thread("Failed", finished(FINISHED, "failed")))).toBe("to-review");
  });

  it("puts settled or visited finished work in done", () => {
    expect(
      classifyInboxThread(
        thread("Write the setup guide", { ...finished(FINISHED), lastVisitedAt: SEEN }),
      ),
    ).toBe("done");
    expect(
      classifyInboxThread(
        thread("Settled", { ...finished(FINISHED), lastVisitedAt: SEEN, settledAt: SEEN }),
      ),
    ).toBe("done");
  });

  it("honors settlement until a newer completion arrives", () => {
    expect(classifyInboxThread(thread("Settled", { ...finished(FINISHED), settledAt: SEEN }))).toBe("done");
    expect(classifyInboxThread(thread("New", { ...finished(SEEN), settledAt: FINISHED }))).toBe("to-review");
  });

  it("leaves working, archived, and never-started threads as other", () => {
    expect(
      classifyInboxThread(
        thread("Working", {
          runtime: { status: "running", activeRunId: "run" },
          latestRun: { runId: "run", status: "running", startedAt: VISITED, completedAt: null },
        }),
      ),
    ).toBe("other");
    expect(classifyInboxThread(thread("Archived", { archivedAt: FINISHED }))).toBe("other");
    expect(classifyInboxThread(thread("Fresh"))).toBe("other");
    expect(
      classifyInboxThread(
        thread("Idle", {
          ...finished(FINISHED),
          runtime: { status: "idle", activeRunId: null },
        }),
      ),
    ).toBe("other");
  });
});

describe("groupInboxThreads", () => {
  it("sorts needs-input, then to-review, then done, across projects", () => {
    const grouped = groupInboxThreads([
      thread("Write the setup guide", {
        projectId: "docs",
        ...finished("2026-12-30T09:00:00.000Z"),
        lastVisitedAt: SEEN,
      }),
      thread("Working", {
        projectId: "app",
        runtime: { status: "running", activeRunId: "run" },
        latestRun: { runId: "run", status: "running", startedAt: VISITED, completedAt: null },
      }),
      thread("Rotate the webhook", { projectId: "ops", ...finished(FINISHED) }),
      thread("Triage bot for CoS", {
        projectId: "cos",
        hasPendingUserInput: true,
        updatedAt: "2026-12-30T08:00:00.000Z",
      }),
      thread("Older question", {
        projectId: "app",
        hasPendingApprovals: true,
        updatedAt: "2026-12-30T07:00:00.000Z",
      }),
    ]);
    expect(grouped["needs-input"].map(({ title }) => title)).toEqual([
      "Triage bot for CoS",
      "Older question",
    ]);
    expect(grouped["to-review"].map(({ title }) => title)).toEqual(["Rotate the webhook"]);
    expect(grouped.done.map(({ title }) => title)).toEqual(["Write the setup guide"]);
    expect(grouped.other.map(({ title }) => title)).toEqual(["Working"]);
    expect(
      inboxThreads(
        grouped.other.concat(grouped.done, grouped["to-review"], grouped["needs-input"]),
      ).map(({ title }) => title),
    ).toEqual([
      "Triage bot for CoS",
      "Older question",
      "Rotate the webhook",
      "Write the setup guide",
    ]);
  });

  it("counts only needs-input and to-review", () => {
    expect(
      inboxWaitingCount([
        thread("Ask", { hasPendingUserInput: true }),
        thread("Review", finished(FINISHED)),
        thread("Seen", { ...finished(FINISHED), lastVisitedAt: SEEN }),
        thread("Working", {
          runtime: { status: "running", activeRunId: "run" },
          latestRun: { runId: "run", status: "running", startedAt: VISITED, completedAt: null },
        }),
      ]),
    ).toBe(2);
  });
});
