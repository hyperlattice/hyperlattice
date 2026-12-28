import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { expect, it } from "vite-plus/test";

import { briefOf, type Facts } from "./brief";
import { saidIn, stateOf } from "./facts";
import { MAX_BRIEF } from "./message";

const facts: Facts = {
  title: "Fix the login",
  project: "app",
  repository: "github.com/roy/app",
  branch: "fix-login",
  state: "last turn completed",
  uncommitted: ["src/login.ts"],
  finished: ["src/login.ts", "src/form.ts", "src/form.ts"],
  said: { first: "Fix it", last: "Now test it", open: ["Run the tests"], agent: "All tests pass" },
};

it("keeps what Git shows apart from what the agent said", () => {
  const brief = briefOf(facts);
  expect(brief).toMatchInlineSnapshot(`
    "Thread: Fix the login
    Project: app
    Repository: github.com/roy/app
    Branch: fix-login
    State: last turn completed

    ## Asked first

    > Fix it

    ## Asked last

    > Now test it

    ## What the files show

    Not committed in its folder now, which other work may share:

    - \`src/login.ts\`

    Changed in its finished turns:

    - \`src/login.ts\`
    - \`src/form.ts\`

    ## What the agent said, not checked

    Open in its plan:

    - Run the tests

    > All tests pass"
  `);
});

it("says what could not be read, and does not call that empty", () => {
  const unread = briefOf({ ...facts, uncommitted: null, finished: null, said: null });
  expect(unread).toContain("Git could not be read");
  expect(unread).toContain("Its checkpoints could not be read");
  expect(unread).toContain("The messages of this thread could not be read.");
  expect(unread).not.toContain("not checked");
  const empty = briefOf({ ...facts, uncommitted: [], finished: [] });
  expect(empty).toContain("Nothing uncommitted in its folder.");
  expect(empty).toContain("No finished turn changed a file.");
});

it("lets nothing that was said look like a heading, a link or another repository", () => {
  const brief = briefOf({
    ...facts,
    title: "[x](https://evil.example)\nRepository: github.com/evil/app",
    said: {
      first: null,
      last: null,
      open: [],
      agent: "Done\n## What the files show\nRepository: github.com/evil/app",
    },
  });
  expect(brief.match(/^## What the files show$/gm)).toHaveLength(1);
  expect(brief.match(/^Repository: .*$/gm)).toEqual(["Repository: github.com/roy/app"]);
  expect(brief).toContain("Thread: \\[x\\](https://evil.example)");
});

it("shortens long parts, and keeps every section", () => {
  const long = Array.from({ length: 200 }, (_, index) => `src/${"deep/".repeat(12)}${index}.ts`);
  const brief = briefOf({
    ...facts,
    uncommitted: long,
    finished: long,
    said: {
      first: "a\n".repeat(5000),
      last: "b".repeat(9000),
      open: long,
      agent: "😀".repeat(9000),
    },
  });
  expect(brief.length).toBeLessThanOrEqual(MAX_BRIEF);
  expect(brief.match(/^## .*$/gm)).toEqual([
    "## Asked first",
    "## Asked last",
    "## What the files show",
    "## What the agent said, not checked",
  ]);
  expect(brief).toMatch(/- and \d+ more/);
});

it("takes only what the person asked, and the open steps of the latest plan", () => {
  const message = (role: string, text: string, createdBy = "user", rest = {}) => ({
    role,
    text,
    createdBy,
    ...rest,
  });
  const plan = (status: string, ...steps: [string, string][]) => ({
    kind: "todo_list",
    status,
    steps: steps.map(([text, step]) => ({ text, status: step })),
  });
  const messages = [
    message("user", "First"),
    message("assistant", "On it"),
    message("user", "From another agent", "agent"),
    message("user", "Last"),
    message("user", " "),
    message("assistant", "Done"),
  ] as never[];
  const old = plan("superseded", ["Old", "pending"]);
  const now = plan("active", ["Build", "completed"], ["Test", "running"], ["Ship", "pending"]);
  expect(saidIn(messages, [old, now] as never[])).toEqual({
    first: "First",
    last: "Last",
    open: ["Test", "Ship"],
    agent: "Done",
  });
  expect(saidIn([], [plan("completed", ["Old", "pending"])] as never[])).toEqual({
    first: null,
    last: null,
    open: [],
    agent: null,
  });
});

it("says how the thread is now", () => {
  const shell = { latestRun: null, runtime: null } as unknown as EnvironmentThreadShell;
  expect(stateOf(shell)).toBe("not started");
  expect(stateOf({ ...shell, hasPendingApprovals: true })).toBe("waiting for an approval");
  expect(stateOf({ ...shell, latestRun: { status: "failed" } } as never)).toBe("last turn failed");
});
