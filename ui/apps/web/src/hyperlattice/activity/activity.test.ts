import type {
  EnvironmentProject,
  EnvironmentThreadShell,
} from "@t3tools/client-runtime/state/shell";
import {
  ACTIVITY_DONE_MS,
  ACTIVITY_MAX_FILES,
  ACTIVITY_MAX_THREADS,
  ActivityReport,
  type EnvironmentId,
  filesInCommonWith,
  sameFiles,
} from "@t3tools/contracts";
import * as Schema from "effect/Schema";
import { describe, expect, it, vi } from "vite-plus/test";

import type { Person } from "../people-state";
import { makeChangeReader } from "./changes";
import { type OthersThread, othersThreads, reportOf } from "./others";

const NOW = Date.parse("2026-12-22T12:00:00Z");
const ago = (ms: number) => new Date(NOW - ms).toISOString();
const id = (name: string) => name as EnvironmentId;

const person = (name: string, environment: string, rest = {}): Person => ({
  key: name,
  name,
  you: false,
  devices: [
    {
      key: environment,
      name: `${name}'s laptop`,
      here: false,
      online: true,
      environment: id(environment),
      link: null,
      agents: [],
      problem: null,
      working: [],
    },
  ],
  ...rest,
});
const project = (environmentId: string, projectId: string, repository: string | null) =>
  ({
    environmentId,
    id: projectId,
    workspaceRoot: `/${environmentId}/${projectId}`,
    repositoryIdentity: repository && { canonicalKey: repository },
  }) as unknown as EnvironmentProject;
const thread = (environmentId: string, title: string, rest = {}) =>
  ({
    environmentId,
    id: title,
    projectId: "app",
    title,
    modelSelection: { instanceId: "codex", model: "gpt-6" },
    branch: "main",
    worktreePath: null,
    lineage: { parentThreadId: null, relationshipToParent: null },
    latestRun: { runId: "run", status: "running", completedAt: null },
    runtime: { status: "running", activeRunId: "run" },
    updatedAt: ago(1000),
    archivedAt: null,
    deletedAt: null,
    hasPendingApprovals: false,
    hasPendingUserInput: false,
    ...rest,
  }) as unknown as EnvironmentThreadShell;
const ended = (ms: number) => ({
  latestRun: { runId: "run", status: "completed", completedAt: ago(ms) },
  runtime: null,
});

const world = (threads: EnvironmentThreadShell[], change = {}) =>
  othersThreads({
    people: [person("Roy", "here", { you: true }), person("Sam", "sam")],
    projects: [
      project("here", "copy", "github.com/acme/app"),
      project("sam", "app", "github.com/acme/app"),
      project("sam", "private", "github.com/sam/diary"),
      project("sam", "local", null),
    ],
    threads,
    providers: new Map(),
    primary: id("here"),
    now: NOW,
    ...change,
  });

describe("others' threads", () => {
  it("are those in a repository that is also here, whatever the project is called", () => {
    const seen = world([
      thread("sam", "Fix login"),
      thread("sam", "Diary", { projectId: "private" }),
      thread("sam", "No remote", { projectId: "local" }),
      thread("here", "Mine", { projectId: "copy" }),
    ]);
    expect(seen).toMatchObject([
      {
        title: "Fix login",
        person: "Sam",
        device: "Sam's laptop",
        agent: "Codex",
        state: "working",
        folder: "/sam/app",
      },
    ]);
  });

  it("leave out subagents, old, archived and never started ones, and put working ones first", () => {
    const seen = world([
      thread("sam", "Just done", ended(60_000)),
      thread("sam", "Question", { hasPendingUserInput: true }),
      thread("sam", "Working"),
      thread("sam", "Yesterday", ended(ACTIVITY_DONE_MS)),
      thread("sam", "Forgotten question", {
        hasPendingUserInput: true,
        updatedAt: ago(48 * 60 * 60_000),
      }),
      thread("sam", "Archived", { archivedAt: ago(5) }),
      thread("sam", "Empty", { latestRun: null, runtime: null }),
      thread("sam", "Child", { lineage: { relationshipToParent: "subagent" } }),
    ]);
    expect(seen.map(({ title, state }) => [title, state])).toEqual([
      ["Working", "working"],
      ["Question", "waiting"],
      ["Just done", "done"],
    ]);
  });

  it("are gone once their person is offline or no longer linked", () => {
    const threads = [thread("sam", "Fix login")];
    const offline = person("Sam", "sam");
    offline.devices[0]!.online = false;
    expect(world(threads, { people: [offline] })).toEqual([]);
    expect(world(threads, { people: [] })).toEqual([]);
  });

  it("fit the limits of the server", () => {
    const many = Array.from({ length: ACTIVITY_MAX_THREADS + 5 }, (_, index) =>
      thread("sam", `${index} ${"🙂".repeat(400)}\n`, { branch: "b".repeat(500) }),
    );
    const seen = world(many);
    const files = Array.from({ length: 90 }, (_, index) => `${"d/".repeat(300)}${index}`);
    const report = reportOf(seen, new Map([[seen[0]!.key, { files, more: 3 }]]));
    expect(Schema.is(ActivityReport)(report)).toBe(true);
    expect(report.threads).toHaveLength(ACTIVITY_MAX_THREADS);
    expect(report.threads[0]!.moreFiles).toBe(3 + 90 - ACTIVITY_MAX_FILES);
    expect(report.threads[1]!.files).toBeNull();
    expect(JSON.stringify(report)).not.toContain("\\ud83d\u2026");
  });
});

describe("changed files", () => {
  const working = world([thread("sam", "Fix login")]);
  const done = (ms: number): OthersThread[] => world([thread("sam", "Fix login", ended(ms))]);
  const reader = () => {
    const read = {
      finished: vi.fn(async (): Promise<string[] | null> => ["b.ts", "a.ts"]),
      uncommitted: vi.fn(async (): Promise<string[] | null> => ["c.ts", "a.ts"]),
    };
    return { read, refresh: makeChangeReader(read) };
  };
  const [key = ""] = working.map((it) => it.key);

  it("checks the thread's worktree immediately when its checkout changes", async () => {
    const { read, refresh } = reader();
    await refresh(working, NOW);
    const moved = world([thread("sam", "Fix login", { worktreePath: "/sam/fix" })]);
    await refresh(moved, NOW + 1);
    expect(read.uncommitted).toHaveBeenLastCalledWith("sam", "/sam/fix");
  });

  it("bounds concurrent projections and drops queued work after comparisons stop", async () => {
    const { read, refresh } = reader();
    const many = world(Array.from({ length: 20 }, (_, index) => thread("sam", `${index}`)));
    const pending = refresh(many, NOW);
    expect(read.finished).toHaveBeenCalledTimes(3);
    await refresh([], NOW + 1, false);
    await pending;
    expect(read.finished).toHaveBeenCalledTimes(3);
    expect((await refresh(many, NOW + 2, false)).size).toBe(0);
  });

  it("ask again for the uncommitted ones only while a turn runs", async () => {
    const { read, refresh } = reader();
    expect((await refresh(working, NOW)).get(key)).toEqual({
      files: ["c.ts", "a.ts", "b.ts"],
      more: 0,
    });
    await refresh(working, NOW + 30_000);
    expect(read.finished).toHaveBeenCalledTimes(1);
    expect(read.uncommitted).toHaveBeenCalledTimes(2);
  });

  it("keep checkpoint order and counts when overlapping checkout changes disappear", async () => {
    const { read, refresh } = reader();
    const paths = Array.from({ length: ACTIVITY_MAX_FILES + 2 }, (_, i) => `${i}.ts`);
    const finished = [...paths, ...paths.toReversed()];
    Object.freeze(finished);
    read.finished.mockResolvedValue(finished);
    read.uncommitted.mockResolvedValueOnce(["temp.ts", "2.ts"]).mockResolvedValue([]);
    expect((await refresh(working, NOW)).get(key)).toEqual({
      files: ["temp.ts", "2.ts", "0.ts", "1.ts", ...paths.slice(3, ACTIVITY_MAX_FILES - 1)],
      more: 3,
    });
    expect((await refresh(working, NOW + 30_000)).get(key)).toEqual({
      files: paths.slice(0, ACTIVITY_MAX_FILES),
      more: 2,
    });
    expect(read.finished).toHaveBeenCalledTimes(1);
  });

  it("retry failed checkpoints even when checkout changes were available", async () => {
    const { read, refresh } = reader();
    read.finished.mockResolvedValueOnce(null);
    read.uncommitted.mockResolvedValueOnce(["temp.ts"]).mockResolvedValue(null);
    expect((await refresh(working, NOW)).get(key)?.files).toEqual(["temp.ts"]);
    expect((await refresh(working, NOW + 30_000)).get(key)?.files).toEqual(["b.ts", "a.ts"]);
    expect(read.finished).toHaveBeenCalledTimes(2);
  });

  it("are read once more after a turn, and then left alone", async () => {
    const { read, refresh } = reader();
    await refresh(done(10_000), NOW);
    await refresh(done(10_000), NOW + 30_000);
    expect(read.finished).toHaveBeenCalledTimes(2);
    await refresh(done(10_000), NOW + 120_000);
    const last = await refresh(done(10_000), NOW + 150_000);
    expect(read.finished).toHaveBeenCalledTimes(2);
    expect(read.uncommitted).not.toHaveBeenCalled();
    expect(last.get(key)?.files).toEqual(["b.ts", "a.ts"]);
  });

  it("are unknown, not none, when they can't be read", async () => {
    const { read, refresh } = reader();
    read.finished.mockResolvedValue(null);
    read.uncommitted.mockResolvedValue(null);
    expect((await refresh(working, NOW)).has(key)).toBe(false);
  });

  it("ask once for threads that share a checkout, and for a few threads at a time", async () => {
    const { read, refresh } = reader();
    const many = world(Array.from({ length: 20 }, (_, index) => thread("sam", `${index}`)));
    await refresh(many, NOW);
    expect(read.uncommitted).toHaveBeenCalledTimes(1);
    expect(read.finished).toHaveBeenCalledTimes(12);
    expect((await refresh(many, NOW + 30_000)).size).toBe(20);
  });

  it("overlap whatever the slashes and case", () => {
    expect(sameFiles(["Auth/Session.rs", "b.ts"], ["auth\\session.rs"])).toEqual([
      "Auth/Session.rs",
    ]);
  });

  it("keeps each thread's file order, spelling and duplicates across repeated matches", () => {
    const match = filesInCommonWith(["./auth\\session.rs/", "b.ts", "B.ts"]);
    expect(match([])).toEqual([]);
    expect(match(["B.ts", "other", "Auth/Session.rs", "B.ts"])).toEqual([
      "B.ts",
      "Auth/Session.rs",
      "B.ts",
    ]);
    expect(match(["other", "././AUTH\\session.rs"])).toEqual(["././AUTH\\session.rs"]);
    expect(filesInCommonWith([])(["b.ts"])).toEqual([]);
  });
});
