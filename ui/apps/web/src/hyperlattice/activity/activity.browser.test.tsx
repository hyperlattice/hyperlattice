import "../../index.css";
import type { ActivityReport } from "@t3tools/contracts";
import { useState } from "react";
import { page, userEvent } from "vite-plus/test/browser";
import { afterEach, expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  reports: [] as unknown[],
  links: null as unknown,
  listeners: new Set<() => void>(),
}));
const repositoryIdentity = { canonicalKey: "github.com/acme/app" };
const thread = (id: string, title: string, rest = {}) => ({
  environmentId: "sam",
  id,
  title,
  projectId: "app",
  modelSelection: { instanceId: "codex", model: "gpt-6" },
  branch: "fix-login",
  worktreePath: null,
  lineage: { relationshipToParent: null },
  latestRun: { runId: "run", status: "running", completedAt: null },
  runtime: { status: "running", activeRunId: "run" },
  updatedAt: new Date().toISOString(),
  archivedAt: null,
  deletedAt: null,
  ...rest,
});
const done = {
  latestRun: { runId: "run", status: "completed", completedAt: new Date().toISOString() },
  runtime: null,
};
const threads = [
  thread("tiles", "Rewrite the map tiles"),
  thread("login", "Fix login"),
  thread("pages", "Export page numbers", { hasPendingUserInput: true }),
  thread("docs", "Write docs", done),
];
const projects = [
  { environmentId: "here", id: "copy", workspaceRoot: "/copy", repositoryIdentity },
  { environmentId: "sam", id: "app", workspaceRoot: "/app", repositoryIdentity },
];

vi.mock("@tanstack/react-router", async (original) => ({
  ...(await original<object>()),
  useNavigate: () => mocks.navigate,
}));
vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useProject: () => projects[0],
  useProjects: () => projects,
  useQuietThreadShells: () => threads,
  useThreadWorkspace: () => ({ worktreePath: null }),
}));
vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironmentProvidersIgnoringCheckedAt: () => new Map(),
  usePrimaryEnvironmentId: () => "here",
}));
vi.mock("../links", async (original) => {
  const { useSyncExternalStore } = await import("react");
  return {
    ...(await original<object>()),
    useLinks: () => ({
      links: useSyncExternalStore(
        (listener) => (mocks.listeners.add(listener), () => mocks.listeners.delete(listener)),
        () => mocks.links,
      ),
    }),
  };
});
vi.mock("../people-state", () => ({
  usePeople: () => [
    { name: "Sam", you: false, devices: [{ online: true, environment: "sam", name: "Laptop" }] },
  ],
}));
vi.mock("../access", () => ({
  activityRequest: async (id: string, report: unknown) => {
    mocks.reports.push([id, report]);
    return new Response("{}");
  },
}));
vi.mock("./changes", async (original) => {
  const actual = await original<typeof import("./changes")>();
  const finished = async (_environment: string, id: string) =>
    id === "login" || id === "mine" ? ["auth/session.rs", "web/login.tsx"] : ["map/tiles.ts"];
  const uncommitted = async () => [];
  return {
    ...actual,
    finishedFiles: finished,
    uncommittedFiles: uncommitted,
    makeChangeReader: () =>
      actual.makeChangeReader({ finished, uncommitted } as Parameters<
        typeof actual.makeChangeReader
      >[0]),
  };
});
const { ActivityRelay } = await import("./ActivityRelay");
const { OthersActivity } = await import("./OthersActivity");

function link(links: unknown) {
  mocks.links = links;
  for (const listener of mocks.listeners) listener();
}
const linked = { paused: false, devices: [{ gets: "guest" }] };

function Chat() {
  const [lane, setLane] = useState<HTMLElement | null>(null);
  return (
    <>
      <ActivityRelay />
      <div ref={setLane} data-testid="lane" />
      <OthersActivity
        environment={"here" as never}
        thread={"mine" as never}
        project={"copy" as never}
        lane={lane}
      />
    </>
  );
}

afterEach(() => {
  mocks.reports.length = 0;
  mocks.links = null;
});

it("reports what linked people do to this device, and takes it back once they are gone", async () => {
  await using _ = await render(<Chat />);
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
  expect(mocks.reports).toEqual([]);

  link(linked);
  await vi.waitFor(() => expect(mocks.reports).toHaveLength(1));
  const [environment, report] = mocks.reports[0] as [string, ActivityReport];
  expect(environment).toBe("here");
  expect(report.threads.map(({ title, state }) => [title, state])).toEqual([
    ["Rewrite the map tiles", "working"],
    ["Fix login", "working"],
    ["Export page numbers", "waiting"],
    ["Write docs", "done"],
  ]);
  expect(report.threads[1]).toMatchObject({
    person: "Sam",
    device: "Laptop",
    agent: "Codex",
    files: ["auth/session.rs", "web/login.tsx"],
  });

  link({ ...linked, paused: true });
  await vi.waitFor(() => expect(mocks.reports.at(-1)).toEqual(["here", { threads: [] }]));
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
});

it("shows who else works here, first those who changed the same files", async () => {
  await using _ = await render(<Chat />);
  link(linked);
  const login = page.getByRole("button", { name: /Sam.*Fix login.*Both changed session.rs \+1/ });
  await expect.element(login).toBeVisible();
  await expect.element(page.getByText("Export page numbers")).not.toBeInTheDocument();
  await userEvent.click(page.getByRole("button", { name: "1 more" }));
  await expect.element(page.getByText(/waiting for an answer/)).toBeVisible();
  await expect.element(page.getByText("Write docs")).not.toBeInTheDocument();
  await page.screenshot({ path: "../../../node_modules/.activity-shots/expanded.png" });
  await userEvent.click(login);
  expect(mocks.navigate).toHaveBeenLastCalledWith({
    to: "/$environmentId/$threadId",
    params: { environmentId: "sam", threadId: "login" },
  });
});
