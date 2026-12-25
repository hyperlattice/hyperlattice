import "../../index.css";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { useLocation } from "@tanstack/react-router";
import { useState } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
let threads: object[] = [];
let answers = true;
Object.assign(window, {
  isTauri: true,
  __TAURI_INTERNALS__: {
    invoke: async (_: string, args: { call?: { method: string } }) => {
      if (!answers) return new Promise(() => {});
      return (
        {
          threads,
          machines: [{ id: "here", name: "Studio PC", owner: null, online: true }],
          own_sessions: ["mine"],
        }[args.call?.method ?? ""] ?? null
      );
    },
  },
});
const { AppResults, Recent, useRecent, useShowsEvery } = await import("./Recent");
const { SidebarProvider } = await import("../../components/ui/sidebar");

const thread = (id: string, tool: string, minutes: number, rest: object = {}) => ({
  id,
  machine: "here",
  native_id: id,
  title: `Thread ${id}`,
  tool,
  state: "idle",
  cwd: "/code/garden",
  updated_at: ago(minutes),
  ...rest,
});
const own = {
  environmentId: "e",
  id: "t",
  projectId: "p",
  title: "Plan the week",
  updatedAt: ago(20),
  latestUserMessageAt: ago(20),
  modelSelection: { instanceId: "claudeAgent", model: "m" },
  latestRun: null,
  runtime: null,
} as unknown as EnvironmentThreadShell;
const agent = { displayName: "Claude", driverKind: "claudeAgent" } as never;
const onOpen = vi.fn();
const onOpenApp = vi.fn();
const onMenu = vi.fn();
const onCommit = vi.fn();

function Page({
  query = "",
  threads = [own],
  labels = null,
  renames = false,
}: {
  query?: string;
  threads?: EnvironmentThreadShell[];
  labels?: ReadonlyMap<string, string> | null;
  renames?: boolean;
}) {
  const href = useLocation({ select: (location) => location.href });
  const every = useShowsEvery();
  const recent = useRecent(query, threads, null);
  const [title, setTitle] = useState("Plan the week");
  return (
    <SidebarProvider>
      <div className="w-64 bg-sidebar">
        <Recent
          recent={recent}
          projects={new Map()}
          projectNames={new Map()}
          agents={new Map([["e", new Map([["claudeAgent", agent]])]])}
          jumpLabels={labels}
          rename={
            renames ? { key: "e:t", title, onChange: setTitle, onCommit, onCancel: () => {} } : null
          }
          onOpen={onOpen}
          onOpenApp={onOpenApp}
          onMenu={onMenu}
        />
        <ul role="listbox" aria-label="Results">
          <AppResults
            rows={recent.found}
            active={1}
            scrolls={false}
            current={recent.current}
            idOf={(index) => `result-${index}`}
            onHighlight={() => {}}
            onOpen={onOpenApp}
          />
        </ul>
        <p>At {href}</p>
        {every ? <p>The whole list</p> : null}
      </div>
    </SidebarProvider>
  );
}
const lines = () =>
  page
    .getByRole("region", { name: "Recent" })
    .getByRole("listitem")
    .elements()
    .map((line) => line.textContent);

beforeEach(() => {
  localStorage.clear();
  vi.clearAllMocks();
  answers = true;
  threads = [
    thread("a", "codex", 5, { state: "working" }),
    thread("b", "claude_code", 60),
    thread("mine", "claude_code", 1),
    thread("old", "codex", 8 * 24 * 60),
  ];
});

it("lists what you did last in every app, with the app where the project was", async () => {
  await using _ = await render(<Page />, { router: "/" });
  await expect.element(page.getByText("Thread a")).toBeVisible();
  const [first, second, third, ...rest] = lines();
  expect(first).toMatch(/^Codex · gardenWorkingThread a$/);
  // One of Hyperlattice's own, between the others.
  expect(second).toMatch(/^Claude.*Plan the week$/);
  expect(third).toMatch(/^Claude · garden.*Thread b$/);
  expect(rest).toEqual([]);

  await userEvent.click(page.getByRole("button", { name: /Plan the week/ }));
  expect(onOpen).toHaveBeenCalledWith({ environmentId: "e", threadId: "t" });
  await userEvent.click(page.getByRole("button", { name: /Thread b/ }));
  expect(onOpenApp).toHaveBeenCalledWith("/apps?session=b&machine=here");
});

it("marks the row of the page that is open", async () => {
  await using _ = await render(<Page />, { router: "/apps?session=b&machine=here" });
  await expect
    .element(page.getByRole("button", { name: /Thread b/ }))
    .toHaveAttribute("aria-current", "page");
});

it("says that a thread needs you, in every app", async () => {
  threads = [thread("a", "codex", 5, { state: "blocked" })];
  const waits = { ...own, hasPendingApprovals: true } as EnvironmentThreadShell;
  await using _ = await render(<Page threads={[waits]} />, { router: "/" });
  await expect.element(page.getByText("Thread a")).toBeVisible();
  expect(lines()).toEqual([
    "Codex · gardenNeeds youThread a",
    expect.stringMatching(/^Claude.*Needs youPlan the week$/),
  ]);
});

it("shows the rows of last time until the first answer", async () => {
  {
    await using _ = await render(<Page />, { router: "/" });
    await expect.element(page.getByText("Working")).toBeVisible();
  }
  answers = false;
  await using _ = await render(<Page />, { router: "/" });
  await expect.element(page.getByText("Thread a")).toBeVisible();
  expect(lines()).toHaveLength(3);
  expect(page.getByText("Working").elements()).toHaveLength(0);
});

it("shows the shortcut, the menu and the title field of a row", async () => {
  const labels = new Map([["e:t", "Ctrl+2"]]);
  await using screen = await render(<Page labels={labels} />, { router: "/" });
  const mine = page.getByRole("button", { name: /Plan the week/ });
  await expect.element(mine.getByText("Ctrl+2")).toBeVisible();
  await userEvent.click(mine, { button: "right" });
  expect(onMenu.mock.calls[0]?.[0]).toEqual({ environmentId: "e", threadId: "t" });

  await screen.rerender(<Page renames />);
  const field = page.getByRole("textbox", { name: "Thread title" });
  await expect.element(field).toHaveFocus();
  await userEvent.fill(field, "Plan the month");
  await userEvent.keyboard("{Enter}");
  expect(onCommit).toHaveBeenCalledExactlyOnceWith(
    { environmentId: "e", threadId: "t" },
    "Plan the month",
  );
});

it("keeps the whole list of Hyperlattice's own threads behind a button", async () => {
  await using _ = await render(<Page />, { router: "/" });
  const more = page.getByRole("button", { name: "All Hyperlattice threads" });
  await expect.element(more).toHaveAttribute("aria-expanded", "false");
  expect(page.getByText("The whole list").elements()).toHaveLength(0);
  await userEvent.click(more);
  await expect.element(page.getByText("The whole list")).toBeVisible();
  await userEvent.click(more);
});

it("finds at most 5 threads of other apps by app or folder", async () => {
  threads = Array.from({ length: 7 }, (_, index) => thread(`c${index}`, "codex", index + 1));
  threads.push(thread("b", "claude_code", 60));
  await using screen = await render(<Page query="codex" />, { router: "/" });
  const found = page.getByRole("option");
  await vi.waitFor(() => expect(found.elements()).toHaveLength(5));
  await expect.element(found.nth(1)).toHaveAttribute("aria-selected", "true");
  await userEvent.click(found.nth(0));
  expect(onOpenApp).toHaveBeenCalledWith("/apps?session=c0&machine=here");
  // The sidebar finds Hyperlattice's own.
  await screen.rerender(<Page query="plan the week" />);
  await vi.waitFor(() => expect(found.elements()).toHaveLength(0));
});
