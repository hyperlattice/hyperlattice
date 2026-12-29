import { beforeEach, expect, it, vi } from "vite-plus/test";

import { filesSince, stateNow, summarize } from "./summary";
import { sharedText, threadDigest, threadFile } from "./shared";
import { readVisit, saveVisit } from "./visits";

const at = (epochMilliseconds: number) => ({ epochMilliseconds });
const message = (id: string, time: number, rest: object = {}) => ({
  id,
  role: "user",
  text: id,
  createdBy: "user",
  runId: null,
  createdAt: at(time),
  ...rest,
});
const by = (name: string) => ({ context: { version: 1, records: [], sender: { name } } });
const run = (status: string, completed: number | null, ordinal = 5) => ({
  ordinal,
  status,
  completedAt: completed === null ? null : at(completed),
});
const thread = (messages: object[], runs: object[] = [], runtimeRequests: object[] = []) =>
  ({ messages, runs, runtimeRequests }) as unknown as Parameters<typeof summarize>[0];
const away = { after: 100, until: 200 };

it("exports only attributed chat text in order and keeps full text out of short summaries", () => {
  const { entries, streaming } = sharedText(
    thread([
      message("latest", 50, by("Sam")),
      message("secret system", 12, { role: "system" }),
      message("secret automation", 13, { scheduledTaskId: "task" }),
      message("secret workflow", 14, { workflowScript: true }),
      message("secret agent", 15, { createdBy: "agent" }),
      message("secret draft", 51, { role: "assistant", streaming: true }),
      message("secret wrapper", 20, {
        context: { guest: { name: "Pat", text: "Hello" }, records: [{ text: "secret" }] },
      }),
      message("opening", 10, { attachments: [{ name: "secret" }] }),
      message("reply", 30, { role: "assistant", text: "a".repeat(400) + "tail" }),
    ]).messages,
    "Ana",
  );
  expect(streaming).toBe(true);
  expect(entries.map((entry) => entry.author)).toEqual(["Ana", "Pat", "Assistant", "Sam"]);
  const digest = threadDigest(entries);
  expect(digest).toContain("Latest request — Sam: latest");
  expect(digest).toContain("No finished reply");
  expect(digest).toContain("…");
  expect(threadFile(digest, [], new Date(100))).not.toContain("tail");
  const file = threadFile(digest, entries, new Date(100));
  expect(file).toContain("tail");
  expect(file).toContain("[1970-01-01T00:00:00.020Z] Pat\nHello");
  expect(file).not.toContain("secret");
});

beforeEach(() => {
  const stored = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => stored.set(key, value),
  });
  return () => vi.unstubAllGlobals();
});

it("names only others, and counts only what happened while you were away", () => {
  const summary = summarize(
    thread(
      [
        message("old", 50, by("Lee")),
        message("mine", 110),
        message("anas", 120, by("Ana")),
        message("wake", 130, { createdBy: "agent" }),
        message("reply", 140, { role: "assistant", runId: "r" }),
        message("later", 250, by("Sam")),
      ],
      [run("completed", 90), run("completed", 150), run("failed", 160), run("completed", 230)],
    ),
    away,
    "Roy",
    null,
  );
  expect(summary).toMatchObject({
    writers: ["Ana"],
    finished: 1,
    failed: 1,
    counted: true,
    ended: true,
    news: true,
    lastOwn: 110,
    newest: 250,
  });
  expect(summary.places).toEqual([["mine"], ["anas"], ["wake"], ["reply", "turn-fold:r"]]);
});

it("orders the news by time, however the thread lists it", () => {
  const messages = [message("two", 120, by("Sam")), message("one", 110, by("Ana"))];
  expect(summarize(thread(messages), away, "Roy", null)).toMatchObject({
    writers: ["Ana", "Sam"],
    places: [["one"], ["two"]],
    asked: "one",
    yours: false,
    lastOwn: -Infinity,
    newest: 120,
  });
});

it("knows if turns may be missing from the count, and if one ended that it does not count", () => {
  const all = { after: -Infinity, until: 200 };
  const later = run("completed", 150, 7);
  expect(summarize(thread([], [later]), away, "Roy", null).counted).toBe(false);
  expect(summarize(thread([], [run("completed", 90, 6), later]), away, "Roy", null).counted).toBe(
    true,
  );
  expect(summarize(thread([], [later]), all, "Roy", "Ana").counted).toBe(false);
  expect(summarize(thread([], [run("completed", 90, 1), later]), all, "Roy", "Ana").counted).toBe(
    true,
  );
  expect(summarize(thread([], [run("interrupted", 150)]), away, "Roy", null)).toMatchObject({
    ended: true,
    news: false,
  });
  expect(summarize(thread([], [run("running", null)]), away, "Roy", null).ended).toBe(false);
});

it("has no news if only you wrote, and some if the agent has a question", () => {
  const mine = [message("mine", 120)];
  expect(summarize(thread(mine), away, "Roy", null).news).toBe(false);
  const asks = [{ status: "pending", createdAt: at(150) }];
  expect(summarize(thread(mine, [], asks), away, "Roy", null).news).toBe(true);
});

it("knows in someone else's thread that unsigned messages are theirs and yours are signed", () => {
  const messages = [message("Fix it", 10), message("mine", 120, by("Roy"))];
  expect(summarize(thread(messages), away, "Roy", "Ana")).toMatchObject({
    starter: "Ana",
    asked: "Fix it",
    yours: true,
    writers: [],
    news: false,
  });
  const all = { after: -Infinity, until: 200 };
  expect(summarize(thread(messages.slice(0, 1)), all, "Roy", "Ana")).toMatchObject({
    yours: false,
    writers: ["Ana"],
  });
});

it("lists each file once, from turns after your visit that still count, newest first", () => {
  const checkpoint = (time: number, ...paths: string[]) => ({
    capturedAt: at(time),
    files: paths.map((path) => ({ path })),
    status: "ready",
  });
  const checkpoints = [
    checkpoint(90, "before.ts"),
    checkpoint(110, "a.ts", "b.ts"),
    { ...checkpoint(115, "undone.ts"), status: "stale" },
    checkpoint(120, "c.ts", "a.ts"),
  ] as unknown as Parameters<typeof filesSince>[0];
  expect(filesSince(checkpoints, 100, 30)).toEqual({ paths: ["c.ts", "a.ts", "b.ts"], count: 3 });
  expect(filesSince(checkpoints, 100, 2)).toEqual({ paths: ["c.ts", "a.ts"], count: 3 });
});

it("says what a thread waits for", () => {
  const shell = (rest: object) =>
    ({
      hasPendingApprovals: false,
      hasPendingUserInput: false,
      hasActionableProposedPlan: false,
      runtime: null,
      latestRun: null,
      ...rest,
    }) as unknown as Parameters<typeof stateNow>[0];
  expect(stateNow(shell({ hasPendingApprovals: true }))).toBe("Waiting for an approval");
  expect(stateNow(shell({ hasPendingUserInput: true }))).toBe("Waiting for an answer");
  expect(
    stateNow(shell({ runtime: { status: "running" }, latestRun: { status: "running" } })),
  ).toBe("Working now");
  expect(stateNow(shell({ latestRun: { status: "failed" } }))).toBe("Stopped by an error");
  expect(stateNow(shell({}))).toBe("Waiting for the next message");
});

it("forgets the oldest visits, and survives a broken store", () => {
  for (let n = 0; n < 320; n++) saveVisit(`t${n}`, n, n + 1);
  saveVisit("t100", 999, 1000);
  expect(readVisit("t0")).toBeNull();
  expect(readVisit("t100")).toEqual({ at: 999, seen: 1000 });
  expect(JSON.parse(localStorage.getItem("hyperlattice.visits")!)).toHaveLength(300);
  localStorage.setItem("hyperlattice.visits", "{broken");
  expect(readVisit("t100")).toBeNull();
  localStorage.setItem("hyperlattice.visits", '[["t1","x",3],null]');
  expect(readVisit("t1")).toBeNull();
});
