import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  deriveProgress,
  formatTimeLeft,
  parsePlanSteps,
  PROGRESS_KEY,
  readProgress,
  rememberProgress,
  setProgress,
  type ProgressThread,
} from "./progress";

const NOW = Date.parse("2026-12-30T18:00:00Z");
const MINUTE = 60_000;
const ago = (ms: number) => new Date(NOW - ms).toISOString();

const kept = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (key: string) => kept.get(key) ?? null,
  setItem: (key: string, value: string) => void kept.set(key, value),
});

beforeEach(() => kept.clear());

const thread = (rest: Partial<ProgressThread> = {}): ProgressThread =>
  ({
    environmentId: "here",
    id: "triage",
    title: "Triage bot for CoS",
    latestRun: {
      runId: "run" as ProgressThread["latestRun"] extends { runId: infer R } | null | undefined
        ? R
        : never,
      status: "running",
      requestedAt: ago(5 * MINUTE),
      startedAt: ago(5 * MINUTE),
      completedAt: null,
      assistantMessageId: null,
    },
    runtime: {
      status: "running",
      activeRunId: "run",
      providerInstanceId: "codex",
      providerName: null,
      lastError: null,
      updatedAt: ago(1000),
    },
    hasPendingApprovals: false,
    hasPendingUserInput: false,
    pendingBackgroundTasks: [],
    lastVisitedAt: ago(10 * MINUTE),
    settledOverride: null,
    ...rest,
  }) as ProgressThread;

const done = (visitedAgo: number | null, rest: Partial<ProgressThread> = {}): ProgressThread =>
  thread({
    latestRun: {
      runId: "run" as ProgressThread["latestRun"] extends { runId: infer R } | null | undefined
        ? R
        : never,
      status: "completed",
      requestedAt: ago(20 * MINUTE),
      startedAt: ago(18 * MINUTE),
      completedAt: ago(2 * MINUTE),
      assistantMessageId: null,
    },
    runtime: null,
    lastVisitedAt: visitedAgo == null ? null : ago(visitedAgo),
    ...rest,
  });

describe("readProgress and setProgress", () => {
  it("stores a percent per thread key and reads it back", () => {
    setProgress("here/triage", 53);
    expect(readProgress("here/triage")).toMatchObject({ percent: 53, lastPercent: 53 });
    expect(JSON.parse(kept.get(PROGRESS_KEY)!)).toEqual({
      "here/triage": { percent: 53, lastPercent: 53 },
    });
  });

  it("stores a plan and clears a key", () => {
    setProgress("here/triage", { done: 3, total: 8, detail: "Draft API" });
    expect(readProgress("here/triage")).toEqual({ done: 3, total: 8, detail: "Draft API" });
    setProgress("here/triage", null);
    expect(readProgress("here/triage")).toBeNull();
  });

  it("ignores a broken store", () => {
    kept.set(PROGRESS_KEY, "{");
    expect(readProgress("here/triage")).toBeNull();
    kept.set(PROGRESS_KEY, "[]");
    expect(readProgress("here/triage")).toBeNull();
  });
});

describe("parsePlanSteps", () => {
  it("reads checklist ticks and named steps", () => {
    expect(parsePlanSteps("- [x] one\n- [ ] two\n- [x] three")).toEqual({ done: 2, total: 3 });
    expect(parsePlanSteps("Working on step 3 of 8")).toEqual({ done: 3, total: 8 });
    expect(parsePlanSteps("4/10 steps finished")).toEqual({ done: 4, total: 10 });
    expect(parsePlanSteps("no plan here")).toBeNull();
  });
});

describe("deriveProgress", () => {
  it("prioritizes current requests and work over a previous completion", () => {
    expect(deriveProgress(done(null, { hasPendingApprovals: true }), NOW).phase).toBe("needs-input");
    expect(deriveProgress(done(null, { remoteWorking: true }), NOW).phase).toBe("working");
  });

  it("is 100 when the latest run completed and is unseen", () => {
    const estimate = deriveProgress(done(10 * MINUTE), NOW);
    expect(estimate.percent).toBe(100);
    expect(estimate.phase).toBe("done");
    expect(estimate.visible).toBe(true);
    expect(estimate.timeLeftMs).toBeNull();
  });

  it("is 100 when the thread is settled", () => {
    const estimate = deriveProgress(done(MINUTE, { settledOverride: "settled" }), NOW);
    expect(estimate.percent).toBe(100);
    expect(estimate.phase).toBe("done");
    expect(estimate.visible).toBe(true);
  });

  it("hides a completed run the user already opened", () => {
    const estimate = deriveProgress(done(MINUTE), NOW);
    expect(estimate.percent).toBe(100);
    expect(estimate.visible).toBe(false);
  });

  it("estimates a working job from elapsed time", () => {
    const early = deriveProgress(thread(), NOW);
    const later = deriveProgress(
      thread({
        latestRun: {
          runId: "run" as ProgressThread["latestRun"] extends { runId: infer R } | null | undefined
        ? R
        : never,
          status: "running",
          requestedAt: ago(20 * MINUTE),
          startedAt: ago(20 * MINUTE),
          completedAt: null,
          assistantMessageId: null,
        },
      }),
      { now: NOW, stored: null },
    );
    expect(early.phase).toBe("working");
    expect(early.source).toBe("elapsed");
    expect(early.percent).toBeGreaterThanOrEqual(5);
    expect(early.percent).toBeLessThanOrEqual(95);
    expect(later.percent).toBeGreaterThan(early.percent!);
    expect(early.timeLeftMs).toBeGreaterThan(0);
  });

  it("does not reuse a previous run's peak task count or last estimate", () => {
    const stored = { runId: "previous", peakTasks: 10, lastPercent: 90 };
    const working = thread({ pendingBackgroundTasks: [{ taskId: "a", kind: "command" }] });
    expect(deriveProgress(working, { now: NOW, stored }).percent).toBe(5);
    const waiting = thread({ hasPendingUserInput: true });
    expect(deriveProgress(waiting, { now: NOW, stored }).percent).toBeNull();
  });

  it("skips unchanged storage writes", () => {
    const write = vi.spyOn(localStorage, "setItem");
    try {
      const working = thread();
      rememberProgress(working, deriveProgress(working, NOW));
      rememberProgress(working, deriveProgress(working, NOW));
      expect(write).toHaveBeenCalledTimes(1);
    } finally {
      write.mockRestore();
    }
  });

  it("uses pending background tasks when they are present", () => {
    const first = deriveProgress(
      thread({
        pendingBackgroundTasks: [
          { taskId: "a", kind: "subagent" },
          { taskId: "b", kind: "command" },
          { taskId: "c", kind: "background_task" },
        ],
      }),
      { now: NOW, stored: null },
    );
    expect(first.source).toBe("tasks");
    expect(first.percent).toBe(5);
    expect(first.detail).toBe("3 background tasks");

    const later = deriveProgress(
      thread({
        pendingBackgroundTasks: [{ taskId: "c", kind: "background_task" }],
      }),
      { now: NOW, stored: { peakTasks: 3 } },
    );
    expect(later.source).toBe("tasks");
    expect(later.percent).toBe(67);
  });

  it("uses a stored plan or steps mentioned in the thread text", () => {
    const stored = deriveProgress(thread(), {
      now: NOW,
      stored: { done: 4, total: 8 },
    });
    expect(stored.source).toBe("plan");
    expect(stored.percent).toBe(50);
    expect(stored.detail).toBe("Step 4 of 8");

    const text = deriveProgress(thread(), {
      now: NOW,
      stored: null,
      text: "- [x] parse\n- [x] draft\n- [ ] review\n- [ ] ship",
    });
    expect(text.source).toBe("plan");
    expect(text.percent).toBe(50);
  });

  it("lets an explicit stored percent win while working", () => {
    setProgress("here/triage", 53);
    const estimate = deriveProgress(thread(), NOW);
    expect(estimate.percent).toBe(53);
    expect(estimate.source).toBe("explicit");
    expect(estimate.timeLeftMs).toBe(Math.round((5 * MINUTE * 47) / 53));
  });

  it("keeps the last estimate when the job needs input", () => {
    const working = thread();
    const estimate = deriveProgress(working, { now: NOW, stored: null });
    expect(kept.size).toBe(0);
    rememberProgress(working, estimate);
    const waiting = deriveProgress(thread({ hasPendingUserInput: true }), NOW);
    expect(waiting.phase).toBe("needs-input");
    expect(waiting.needsInput).toBe(true);
    expect(waiting.percent).not.toBeNull();
    expect(waiting.indeterminate).toBe(false);
    expect(waiting.hover).toContain("Needs input");
  });

  it("is indeterminate with needs-input when there is no last estimate", () => {
    const estimate = deriveProgress(
      thread({ hasPendingUserInput: true }),
      { now: NOW, stored: null },
    );
    expect(estimate.phase).toBe("needs-input");
    expect(estimate.percent).toBeNull();
    expect(estimate.indeterminate).toBe(true);
    expect(estimate.timeLeftMs).toBeNull();
  });

  it("estimates time left only between 5 and 95 percent", () => {
    const mid = deriveProgress(thread(), { now: NOW, stored: { percent: 50 } });
    expect(mid.timeLeftMs).toBe(5 * MINUTE);

    const low = deriveProgress(thread(), { now: NOW, stored: { percent: 4 } });
    expect(low.percent).toBe(4);
    expect(low.timeLeftMs).toBeNull();

    const high = deriveProgress(thread(), { now: NOW, stored: { percent: 96 } });
    expect(high.percent).toBe(96);
    expect(high.timeLeftMs).toBeNull();
  });
});

describe("formatTimeLeft", () => {
  it("uses seconds, minutes, then hours", () => {
    expect(formatTimeLeft(12_000)).toBe("12s left");
    expect(formatTimeLeft(4 * MINUTE)).toBe("4m left");
    expect(formatTimeLeft(90 * MINUTE)).toBe("1h 30m left");
  });
});
