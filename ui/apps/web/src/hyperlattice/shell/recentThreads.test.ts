import { expect, it } from "vite-plus/test";

import { type Machine, recentIn, type Session } from "./recentThreads";

const NOW = Date.parse("2026-12-24T12:00:00Z");
const ago = (days: number) => new Date(NOW - days * 24 * 60 * 60 * 1000).toISOString();
const machines: Machine[] = [
  { id: "here", name: "Studio PC", owner: null, online: true },
  { id: "laptop", name: "Laptop", owner: null, online: false },
  { id: "sam", name: "Sam's Mac", owner: "Sam", online: true },
];
const thread = (id: string, days: number, rest: Partial<Session> = {}): Session => ({
  id,
  machine: "here",
  native_id: `n-${id}`,
  title: `Thread ${id}`,
  tool: "codex",
  state: "idle",
  cwd: "C:\\code\\garden\\",
  updated_at: ago(days),
  ...rest,
});
const titles = (threads: Session[], own: string[] = []) =>
  recentIn(threads, machines, own, NOW).map(({ title }) => title);

it("lists the last 7 days of every app, newest first", () => {
  expect(
    titles([
      thread("old", 7.1),
      thread("b", 6.9, { tool: "claude_code" }),
      thread("a", 1),
      thread("c", 3, { machine: "laptop" }),
      thread("undated", 0, { updated_at: "" }),
    ]),
  ).toEqual(["Thread a", "Thread c", "Thread b"]);
});

it("says which app and folder a thread is in", () => {
  const [here, there] = recentIn(
    [
      thread("a", 1, { tool: "claude_code" }),
      thread("b", 2, { machine: "laptop", state: "working", title: " " }),
    ],
    machines,
    [],
    NOW,
  );
  expect(here).toMatchObject({ app: "Claude", appId: "claude", place: "garden", busy: false });
  expect(here?.nativeId).toBe("n-a");
  expect(there?.nativeId).toBeUndefined();
  // It can't be opened in the app here, and nobody knows whether it still works.
  expect(there).toMatchObject({
    title: "Untitled thread",
    app: "Codex",
    appId: null,
    place: "garden · Laptop",
    busy: false,
  });
});

it("says whose answer a thread waits for, instead of that it works", () => {
  const rows = recentIn(
    [
      thread("a", 1, { state: "blocked" }),
      thread("b", 2, { state: "blocked", machine: "laptop" }),
      thread("c", 3, { state: "blocked", machine: "sam" }),
      thread("d", 4, { state: "working" }),
    ],
    machines,
    [],
    NOW,
  );
  expect(rows.map(({ busy, needs }) => ({ busy, needs }))).toEqual([
    { busy: false, needs: "you" },
    // Nobody knows whether a computer that is off still waits.
    { busy: false, needs: null },
    { busy: false, needs: "Sam" },
    { busy: true, needs: null },
  ]);
});

it("leaves out subagents, copies and Hyperlattice's own", () => {
  expect(
    titles(
      [
        thread("a", 1),
        thread("copy", 2, { native_id: "n-a" }),
        thread("child", 1, { is_subagent: true }),
        thread("task", 1, { native_id: "thread:subagent:1" }),
        thread("own", 1),
        thread("elsewhere", 2, { machine: "laptop", native_id: "n-own" }),
      ],
      ["n-own"],
    ),
  ).toEqual(["Thread a", "Thread elsewhere"]);
});

it("has someone else's threads only while they work", () => {
  expect(
    titles([
      thread("done", 0, { machine: "sam" }),
      thread("busy", 0, { machine: "sam", state: "working" }),
      thread("waits", 1, { machine: "sam", state: "blocked" }),
      thread("stranger", 0, { machine: "gone", state: "working" }),
    ]),
  ).toEqual(["Thread busy", "Thread waits"]);
});
