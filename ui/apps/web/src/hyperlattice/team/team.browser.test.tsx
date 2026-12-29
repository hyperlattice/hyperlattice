import "../../index.css";

import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { calls, install, primary, reset, world } from "../people/testWorld";

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  read: vi.fn(),
  status: vi.fn(),
  loaded: true,
}));
vi.mock("@tanstack/react-router", async (original) => ({
  ...(await original<object>()),
  useNavigate: () => mocks.navigate,
}));
vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironments: () => ({ isReady: true, environments: world.environments }),
  useEnvironmentProvidersIgnoringCheckedAt: () => world.providers,
  usePrimaryEnvironmentId: () => primary,
}));
vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useProjects: () => world.projects,
  useQuietThreadShells: () => world.threads,
  useAllEnvironmentShellsBootstrapped: () => mocks.loaded,
}));
vi.mock("../activity/changes", async (original) => {
  const actual = await original<typeof import("../activity/changes")>();
  return {
    ...actual,
    makeChangeReader: () =>
      actual.makeChangeReader({
        finished: async (_: string, thread: string) => {
          mocks.read(thread);
          return ["auth/session.ts", "web/login.tsx", "web/logout.tsx", "mine.ts"];
        },
        uncommitted: async (_: string, folder: string) => {
          mocks.status(folder);
          return [];
        },
      }),
  };
});

install();
const { publishOthers } = await import("../activity/ActivityRelay");
const { SidebarProvider } = await import("../../components/ui/sidebar");
const { usePeople } = await import("../people-state");
const { TeamLink } = await import("./TeamLink");
const { TeamPage } = await import("./TeamPage");

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
const thread = (environmentId: string, id: string, title: string, rest = {}) =>
  ({
    environmentId,
    id,
    title,
    projectId: environmentId === "here" ? "p1" : "s1",
    modelSelection: { instanceId: "codex", model: "gpt-6" },
    branch: "fix-login",
    worktreePath: null,
    lineage: { relationshipToParent: null },
    latestRun: { runId: "run", status: "running", startedAt: ago(5), completedAt: null },
    runtime: { status: "running", activeRunId: "run" },
    updatedAt: ago(1),
    archivedAt: null,
    deletedAt: null,
    snoozedUntil: null,
    hasPendingApprovals: false,
    hasPendingUserInput: false,
    ...rest,
  }) as unknown as EnvironmentThreadShell;
const done = {
  latestRun: { runId: "run", status: "completed", completedAt: ago(90) },
  runtime: null,
};
const everything = () => [
  thread("here", "ask", "Migrate the database", { hasPendingApprovals: true }),
  thread("here", "mine", "Fix the login"),
  thread("sam-mac", "theirs", "Rework sessions"),
  thread("sam-mac", "asks", "Pick a color", { hasPendingUserInput: true }),
  thread("sam-mac", "docs", "Write docs", done),
];

function Link() {
  return <TeamLink people={usePeople()} />;
}
const App = () => (
  <SidebarProvider>
    <div className="w-64">
      <Link />
    </div>
    <TeamPage />
  </SidebarProvider>
);
const group = (name: RegExp) => page.getByRole("region", { name });
const rows = (name: RegExp) =>
  group(name)
    .getByRole("listitem")
    .elements()
    .map((row) => row.textContent);

beforeEach(() => {
  vi.clearAllMocks();
  mocks.loaded = true;
  publishOthers({ threads: [], changes: new Map() });
  reset((next) => {
    next.threads = everything();
  });
});

it("shows what needs you, who works on what, and what finished", async () => {
  await using _ = await render(<App />);
  await expect.element(group(/^Needs you/)).toBeVisible();
  expect(rows(/^Needs you/)).toEqual([
    expect.stringMatching(
      /^RMigrate the databaseYou · Codex · hyperlattice · fix-loginNeeds approval/,
    ),
  ]);
  expect(rows(/^Working/)).toEqual([
    expect.stringMatching(/^RFix the loginYou.*Working· [45]m$/),
    expect.stringMatching(/^SRework sessionsSam Okafor.*Working· [45]m$/),
    expect.stringMatching(/^SPick a colorSam Okafor.*Waiting for Sam· (now|1m)$/),
  ]);
  expect(rows(/^Finished lately/)).toEqual([expect.stringMatching(/^SWrite docs.*Finished· 1h$/)]);
  await expect.element(page.getByRole("button", { name: "Team 1 needs you" })).toBeVisible();
  // Nobody else changed anything here, so there is no reason to read your own files.
  expect(mocks.read).not.toHaveBeenCalled();

  (page.getByRole("button", { name: /^Rework sessions/ }).element() as HTMLElement).focus();
  await userEvent.keyboard("{Enter}");
  expect(mocks.navigate).toHaveBeenLastCalledWith({
    to: "/$environmentId/$threadId",
    params: { environmentId: "sam-mac", threadId: "theirs" },
  });
});

const samChangesTheSame = () =>
  publishOthers({
    threads: [
      { key: "sam-mac/theirs", state: "working", repository: "github.com/roy/hyperlattice" },
    ],
    changes: new Map([
      [
        "sam-mac/theirs",
        { files: ["auth/session.ts", "web/login.tsx", "web/logout.tsx"], more: 0 },
      ],
    ]),
  } as never);
const marked = page.getByRole("button", { name: /(Sam|You) also changed session.ts \+2/ });

it("marks the threads of two people that changed the same files", async () => {
  samChangesTheSame();
  await using _ = await render(<App />);
  await vi.waitFor(() => expect(marked.elements()).toHaveLength(2));
  const titled = (text: string) => expect.stringContaining(`Also changed by ${text}:`);
  await expect.element(marked.nth(0)).toHaveAttribute("title", titled("Sam Okafor"));
  await expect.element(marked.nth(0)).toHaveTextContent("Sam also changed");
  await expect.element(marked.nth(1)).toHaveAttribute("title", titled("You"));
  await expect.element(marked.nth(1)).toHaveTextContent("You also changed");
  await expect.element(page.getByText(/Agree on who goes first/)).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Sam Okafor", exact: true }));
  await vi.waitFor(() => expect(marked.elements()).toHaveLength(1));
  await expect.element(marked.nth(0)).toHaveAttribute("title", titled("You"));
  // Only for your own thread that works, and not for the one that waits.
  expect(mocks.read.mock.calls).toEqual([["mine"]]);
});

it("does not read your files again while you type in the filter", async () => {
  samChangesTheSame();
  await using _ = await render(<App />);
  await vi.waitFor(() => expect(marked.elements()).toHaveLength(2));
  const filter = page.getByRole("searchbox", { name: "Filter threads" });
  await userEvent.fill(filter, "nothing like this");
  await expect.element(page.getByText("0 threads found")).toBeInTheDocument();
  await userEvent.fill(filter, "");
  await vi.waitFor(() => expect(marked.elements()).toHaveLength(2));
  expect(mocks.status).toHaveBeenCalledTimes(1);
});

it("filters by person and text, and says that someone is offline", async () => {
  await using _ = await render(<App />);
  await userEvent.click(page.getByRole("button", { name: "Sam Okafor", exact: true }));
  await expect.element(page.getByText("Fix the login")).not.toBeInTheDocument();
  await expect.element(page.getByText("Rework sessions")).toBeVisible();

  const filter = page.getByRole("searchbox", { name: "Filter threads" });
  await userEvent.fill(filter, "docs");
  await expect.element(page.getByText("Rework sessions")).not.toBeInTheDocument();
  await expect.element(page.getByText("Write docs")).toBeVisible();
  await userEvent.fill(filter, "nothing like this");
  await expect.element(page.getByText("No thread matches the filter.")).toBeVisible();
  await userEvent.fill(filter, "");

  await userEvent.click(page.getByRole("button", { name: /^Ivo Brandt.*offline$/ }));
  await expect.element(page.getByText(/Ivo Brandt is offline/)).toBeVisible();
  expect(page.getByRole("alert").elements()).toHaveLength(0);
  await userEvent.click(page.getByRole("button", { name: "Everyone" }));
  await expect.element(page.getByText("Fix the login")).toBeVisible();
});

it("shows a few at a time", async () => {
  world.threads = Array.from({ length: 11 }, (_, index) =>
    thread("sam-mac", `t${index}`, `Thread ${index}`),
  );
  await using _ = await render(<App />);
  await expect.element(page.getByText("Nothing needs you.")).toBeVisible();
  expect(rows(/^Working/)).toHaveLength(8);
  await userEvent.click(page.getByRole("button", { name: "Show 3 more in Working" }));
  await vi.waitFor(() => expect(rows(/^Working/)).toHaveLength(11));
  // The button is gone, so the first thread that it showed has the focus.
  const ninth = group(/^Working/).getByRole("listitem").elements()[8];
  expect(ninth?.contains(document.activeElement)).toBe(true);
});

it("does not say that nothing happens while threads still load", async () => {
  mocks.loaded = false;
  world.threads = [];
  await using _ = await render(<App />);
  await expect.element(page.getByText("Looking for threads…")).toBeVisible();
  await expect.element(page.getByText("Nothing needs you.")).not.toBeInTheDocument();
});

it("explains itself while you are alone, and helps to link someone", async () => {
  world.threads = [];
  world.links = { ...world.links, devices: [] };
  world.environments = world.environments.slice(0, 1);
  await using _ = await render(<App />);
  await expect.element(page.getByText(/finished in the last 24 hours show here/)).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Link someone" }));
  await expect.element(page.getByRole("button", { name: "Create link" })).toBeVisible();
});

it("offers to resume while sharing is paused", async () => {
  world.links = { ...world.links, paused: true };
  await using _ = await render(<App />);
  await expect.element(page.getByText("Fix the login")).toBeVisible();
  await expect.element(page.getByText("Rework sessions")).not.toBeInTheDocument();
  await userEvent.click(page.getByRole("button", { name: "Resume" }));
  await vi.waitFor(() => expect(calls).toEqual([{ method: "pause", params: { paused: false } }]));
  await expect.element(page.getByText(/Sharing is paused/)).not.toBeInTheDocument();
});
