import type {
  EnvironmentProject,
  EnvironmentThreadShell,
} from "@t3tools/client-runtime/state/shell";
import type { EnvironmentId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import type { Person } from "../people-state";
import { countNeedingYou, matching, overlapsIn, teamThreads } from "./team";

const NOW = Date.parse("2026-12-22T12:00:00Z");
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const ago = (ms: number) => new Date(NOW - ms).toISOString();
const id = (name: string) => name as EnvironmentId;

const person = (name: string, environment: string, rest: Partial<Person> = {}): Person => ({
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
const people = [person("Roy", "here", { you: true }), person("Sam", "sam"), person("Ana", "ana")];
const project = (environmentId: string, projectId: string, repository: string | null) =>
  ({
    environmentId,
    id: projectId,
    title: "app",
    workspaceRoot: `/${environmentId}/${projectId}`,
    repositoryIdentity: repository && { canonicalKey: repository },
  }) as unknown as EnvironmentProject;
const projects = [
  project("here", "app", "github.com/acme/app"),
  project("sam", "app", "github.com/acme/app"),
  project("sam", "site", "github.com/acme/site"),
  project("ana", "app", "github.com/acme/app"),
  project("ana", "local", null),
];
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
    latestRun: { runId: "run", status: "running", startedAt: ago(5 * MINUTE), completedAt: null },
    runtime: { status: "running", activeRunId: "run" },
    updatedAt: ago(1000),
    archivedAt: null,
    deletedAt: null,
    snoozedUntil: null,
    snoozedAt: null,
    hasPendingApprovals: false,
    hasPendingUserInput: false,
    ...rest,
  }) as unknown as EnvironmentThreadShell;
const ended = (ms: number, status = "completed") => ({
  latestRun: { runId: "run", status, completedAt: ago(ms) },
  runtime: null,
});
const world = (threads: EnvironmentThreadShell[], who: readonly Person[] = people) =>
  teamThreads({ people: who, projects, threads, providers: new Map(), now: NOW });
const titles = (threads: readonly { title: string }[]) => threads.map(({ title }) => title);

describe("groups", () => {
  it("hold what you can answer apart from what waits for someone else", () => {
    const { needs, working, finished } = world([
      thread("sam", "Sam asks", { hasPendingApprovals: true }),
      thread("sam", "Sam works"),
      thread("here", "Approve", { hasPendingApprovals: true, updatedAt: ago(MINUTE) }),
      thread("here", "Old question", {
        hasPendingUserInput: true,
        pendingUserInputAt: ago(48 * HOUR),
      }),
      thread("here", "Subagent asks", { pendingSubagentRequest: "approval" }),
      thread("ana", "Failed", ended(HOUR, "failed")),
      thread("ana", "Done", ended(23 * HOUR)),
      thread("ana", "Yesterday", ended(24 * HOUR)),
    ]);
    // Who waited longest comes first, however long that is.
    expect(needs.map(({ title, status }) => [title, status])).toEqual([
      ["Old question", "Has a question"],
      ["Approve", "Needs approval"],
      ["Subagent asks", "Needs approval"],
    ]);
    expect(working.map(({ title, state }) => [title, state])).toEqual([
      ["Sam works", "working"],
      ["Sam asks", "waiting"],
    ]);
    expect(finished.map(({ title, status }) => [title, status])).toEqual([
      ["Failed", "Failed"],
      ["Done", "Finished"],
    ]);
  });

  it("say since when a turn runs, and not when it last changed", () => {
    const [row] = world([thread("sam", "Sam works")]).working;
    expect(row).toMatchObject({
      person: "Sam",
      agent: "Codex",
      project: "app",
      updatedAt: NOW - 5 * MINUTE,
    });
  });

  it("leave out subagents, archived and never started threads, and devices that are off", () => {
    const offline = person("Sam", "sam");
    offline.devices[0]!.online = false;
    const { needs, working, finished } = world(
      [
        thread("sam", "Offline"),
        thread("gone", "Unknown device"),
        thread("here", "Archived", { archivedAt: ago(5) }),
        thread("here", "Child", { lineage: { relationshipToParent: "subagent" } }),
        thread("here", "Empty", { latestRun: null, runtime: null }),
      ],
      [people[0]!, offline],
    );
    expect([...needs, ...working, ...finished]).toEqual([]);
  });

  it("hides cached threads immediately when sharing is revoked on an online device", () => {
    const revoked = person("Sam", "sam");
    revoked.devices[0]!.link = { gets: "none" } as NonNullable<Person["devices"][number]["link"]>;
    expect(world([thread("sam", "Private")], [revoked]).working).toEqual([]);
  });
});

it("counts for the sidebar exactly what the page lists as needing you", () => {
  const threads = [
    thread("here", "Approve", { hasPendingApprovals: true }),
    thread("here", "Guest wrote", { pendingGuestMessageCount: 1 }),
    thread("here", "Works"),
    thread("sam", "Sam asks", { hasPendingApprovals: true }),
    thread("here", "Archived", { hasPendingApprovals: true, archivedAt: ago(5) }),
  ];
  expect(titles(world(threads).needs)).toEqual(["Approve", "Guest wrote"]);
  expect(countNeedingYou(people, threads, NOW)).toBe(2);
});

it("filters by person and by words in any field", () => {
  const { working } = world([
    thread("here", "Fix login"),
    thread("sam", "Fix login"),
    thread("sam", "Docs", { branch: "login-docs" }),
  ]);
  expect(matching(working, "Sam", "")).toHaveLength(2);
  expect(titles(matching(working, null, "  LOGIN docs "))).toEqual(["Docs"]);
  expect(matching(working, null, "you fix").map(({ person }) => person)).toEqual(["Roy"]);
  expect(matching(working, "Ana", "")).toEqual([]);
});

describe("overlap", () => {
  const files = (...list: string[]) => ({ files: list, more: 0 });

  it("is what different people changed in the same repository", () => {
    const { working } = world([
      thread("here", "Mine"),
      thread("sam", "Sams"),
      thread("ana", "Local", { projectId: "local" }),
      thread("ana", "Unknown"),
    ]);
    const found = overlapsIn(
      working,
      new Map([
        ["here/Mine", files("auth/session.ts", "web/login.tsx", "mine.ts")],
        ["sam/Sams", files("Auth\\session.ts", "web/login.tsx")],
        ["ana/Local", files("web/login.tsx")],
      ]),
    );
    expect([...found.keys()].toSorted()).toEqual(["here/Mine", "sam/Sams"]);
    expect(found.get("here/Mine")).toEqual({
      files: ["auth/session.ts", "web/login.tsx"],
      people: ["Sam"],
    });
    expect(found.get("sam/Sams")?.people).toEqual(["You"]);
  });

  it("names each person once with you first, and keeps the newest change first", () => {
    const { working } = world([
      thread("ana", "Anas"),
      thread("sam", "One"),
      thread("sam", "Two"),
      thread("sam", "Elsewhere", { projectId: "site" }),
      thread("here", "Mine"),
    ]);
    const found = overlapsIn(
      working,
      new Map([
        ["ana/Anas", files("c.ts", "b.ts", "a.ts", "own.ts")],
        ["sam/One", files("a.ts", "b.ts")],
        ["sam/Two", files("b.ts")],
        ["sam/Elsewhere", files("c.ts")],
        ["here/Mine", files("c.ts")],
      ]),
    );
    expect(found.get("ana/Anas")).toEqual({
      files: ["c.ts", "b.ts", "a.ts"],
      people: ["You", "Sam"],
    });
    expect(found.get("sam/Two")).toEqual({ files: ["b.ts"], people: ["Ana"] });
    expect(found.get("here/Mine")).toEqual({ files: ["c.ts"], people: ["Ana"] });
    expect(found.has("sam/Elsewhere")).toBe(false);
  });

  it("is not between threads of one person, nor with finished ones", () => {
    const groups = world([
      thread("sam", "One"),
      thread("sam", "Two"),
      thread("here", "Done", ended(MINUTE)),
    ]);
    const same = files("a.ts");
    const found = overlapsIn(
      [...groups.working, ...groups.finished],
      new Map([
        ["sam/One", same],
        ["sam/Two", same],
        ["here/Done", same],
      ]),
    );
    expect(found.size).toBe(0);
  });
});
