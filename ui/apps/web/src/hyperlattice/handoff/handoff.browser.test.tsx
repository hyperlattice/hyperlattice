import "../../index.css";

import type { ScopedThreadRef } from "@t3tools/contracts";
import { useLocation } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { calls, install, message, primary, reset, setMessages, world } from "../people/testWorld";
import type { Facts } from "./brief";

const mocks = vi.hoisted(() => ({ facts: vi.fn() }));

const environmentOf = (id: string) =>
  world.environments.find(({ environmentId }) => environmentId === id) ?? null;
const threadOf = (ref: ScopedThreadRef | null) =>
  world.threads.find(
    ({ environmentId, id }) => environmentId === ref?.environmentId && id === ref.threadId,
  ) ?? null;

vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironments: () => ({ isReady: true, environments: world.environments }),
  useEnvironment: environmentOf,
  readEnvironment: environmentOf,
  useEnvironmentProvidersIgnoringCheckedAt: () => world.providers,
  usePrimaryEnvironmentId: () => primary,
  readPrimaryEnvironmentId: () => primary,
}));
vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useProjects: () => world.projects,
  readProjects: () => world.projects,
  useQuietThreadShells: () => world.threads,
  useQuietThreadShell: threadOf,
  readThreadShell: threadOf,
}));
vi.mock("./facts", () => ({ readFacts: mocks.facts }));

install();
const { AppAtomRegistryProvider } = await import("../../rpc/atomRegistry");
const { useLinks } = await import("../links");
const { DraftId, useComposerDraftStore } = await import("../../composerDraftStore");
const { SidebarProvider } = await import("../../components/ui/sidebar");
const { MessagesPage } = await import("../talk/MessagesPage");
const { WatchingBar } = await import("../ai/SourcePicker");
const { HandOffDialogHost } = await import("./HandOffDialog");
const { chooseHandOff, handOffMenu } = await import("./menu");
const { handoffText, suggestionText } = await import("./message");

const SAM = "person-Sam Okafor";
const mine = { environmentId: "here", threadId: "t1" } as ScopedThreadRef;
const theirs = { environmentId: "sam-mac", threadId: "t2" } as ScopedThreadRef;
const facts: Facts = {
  title: "Fix the login redirect",
  project: "hyperlattice",
  repository: "github.com/roy/hyperlattice",
  branch: null,
  state: "last turn completed",
  uncommitted: ["src/login.ts"],
  finished: [],
  said: { first: "Fix it", last: null, open: [], agent: "It works" },
};

/** Sam sees new threads of the project, and `t1` is older than that. */
const share = (show: string[]) => ({
  p1: { since: "2026-12-20T10:00:00Z", past: false, show, hide: [] },
});

function start(show: string[] | null = [], change: () => void = () => {}) {
  reset((next) => {
    for (const device of next.links.devices) {
      if (device.person.id === SAM && show) device.shares = share(show);
    }
    next.threads = next.threads.map((thread) => ({
      ...thread,
      projectId: thread.environmentId === "here" ? "p1" : "s1",
      createdAt: "2026-12-10T10:00:00Z",
      updatedAt: "2026-12-22T10:00:00Z",
      lineage: { parentThreadId: null, relationshipToParent: null },
      archivedAt: null,
      deletedAt: null,
    })) as unknown as typeof next.threads;
  });
  change();
}

function HandOff(): ReactNode {
  const { links } = useLinks();
  return (
    <AppAtomRegistryProvider>
      {links &&
        handOffMenu(mine).map(({ id, label }) => (
          <button key={id} type="button" onClick={() => chooseHandOff(id, mine)}>
            {label}
          </button>
        ))}
      <HandOffDialogHost />
    </AppAtomRegistryProvider>
  );
}

function Talk(): ReactNode {
  const { pathname } = useLocation();
  return (
    <SidebarProvider>
      {pathname === "/messages" ? <MessagesPage search={{ with: SAM }} /> : <p>At {pathname}</p>}
    </SidebarProvider>
  );
}

/** The draft on screen. */
function opened(screen: Awaited<ReturnType<typeof render>>) {
  const id = DraftId.make(screen.router!.state.location.pathname.split("/").at(-1)!);
  const drafts = useComposerDraftStore.getState();
  return { draft: drafts.getDraftSession(id), prompt: drafts.getComposerDraft(id)?.prompt };
}

const button = (name: string | RegExp) => page.getByRole("button", { name });
const field = (name: string) => page.getByRole("textbox", { name });
const told = () => calls.filter(({ method }) => method === "tell");

async function openFor(person: string) {
  await userEvent.click(button("Hand off to…"));
  await userEvent.click(page.getByRole("combobox", { name: "To" }));
  await userEvent.click(page.getByRole("option", { name: person }));
}

beforeEach(async () => {
  await page.viewport(1100, 900);
  vi.clearAllMocks();
  mocks.facts.mockResolvedValue(facts);
  setMessages(SAM, []);
  useComposerDraftStore.getState().setPrompt(mine, "");
  start();
});

it("does not redirect an open brief when the selected person is unlinked", async () => {
  await using _ = await render(<HandOff />);
  await openFor("Sam Okafor");
  await userEvent.fill(field("Brief"), "Only for Sam");
  await userEvent.click(page.getByRole("switch"));
  const remaining = world.links.devices.find(
    ({ person }) => person.id !== SAM && person.id !== world.links.person.id,
  )!;
  world.links = { ...world.links, devices: [remaining] };
  document.dispatchEvent(new Event("visibilitychange"));
  await expect.element(button("Send")).toBeDisabled();
  await expect.element(page.getByRole("switch")).not.toBeInTheDocument();
  expect(calls).toEqual([]);
  await userEvent.click(button("Cancel"));
  await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
});

it("hands off an edited brief, and shows the thread only when asked to", async () => {
  await using _ = await render(<HandOff />);
  await openFor("Sam Okafor");
  await expect
    .element(field("Brief"))
    .toHaveValue(expect.stringContaining("## What the files show"));
  await expect.element(page.getByText(/Nothing is blacked out/)).toBeVisible();
  await expect.element(page.getByRole("switch")).not.toBeChecked();
  await userEvent.fill(field("Note"), "Please finish the tests");
  await userEvent.fill(field("Brief"), "Only this");
  await userEvent.click(button("Send"));
  await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
  expect(calls).toEqual([
    {
      method: "tell",
      params: {
        person: SAM,
        id: expect.any(String),
        text: "**Handoff from Hyperlattice**\n\n## Note\n\nPlease finish the tests\n\nOnly this",
        reply_to: null,
      },
    },
  ]);
});

it("sends a link and shows the thread with the switch on", async () => {
  await using _ = await render(<HandOff />);
  await openFor("Sam Okafor");
  await userEvent.click(page.getByRole("switch", { name: /Also let Sam open this thread/ }));
  await userEvent.click(button("Send"));
  await vi.waitFor(() =>
    expect(calls.at(-1)).toEqual({
      method: "share_thread",
      params: { devices: ["sam-mac", "sam-pc"], project: "p1", thread: "t1", on: true },
    }),
  );
  expect(told()[0]?.params?.text).toContain(
    "\n[Open the thread](hyperlattice://open/threads/here/t1)\n",
  );
});

it("offers no switch where the project is not shared, and keeps the brief when sending fails", async () => {
  const internals = (window as unknown as { __TAURI_INTERNALS__: { invoke: unknown } })
    .__TAURI_INTERNALS__;
  const working = internals.invoke as (...args: unknown[]) => Promise<unknown>;
  const tried: unknown[] = [];
  await using _ = await render(<HandOff />);
  await openFor("Ana");
  await expect.element(page.getByText(/Ana can't open this thread/)).toBeVisible();
  await expect.element(page.getByRole("switch")).not.toBeInTheDocument();
  internals.invoke = (command: string, args: { call?: (typeof calls)[number] }) => {
    if (args.call?.method !== "tell") return working(command, args);
    tried.push(args.call.params?.id);
    return Promise.reject(new Error("The disk is full."));
  };
  try {
    await userEvent.fill(field("Brief"), "Mine");
    await userEvent.click(button("Send"));
    await expect.element(page.getByText("The disk is full.")).toBeVisible();
    await expect.element(field("Brief")).toHaveValue("Mine");
  } finally {
    internals.invoke = working;
  }
  // The same message again, so it can't arrive twice.
  await userEvent.click(button("Send"));
  await vi.waitFor(() => expect(told()[0]?.params?.id).toBe(tried[0]));
});

it("is not in the menu while you are connected with nobody", async () => {
  start([], () => (world.links.devices = []));
  await using _ = await render(<HandOff />);
  await expect.element(button("Hand off to…")).not.toBeInTheDocument();
});

const brief = "Thread: Rewrite the map tiles\nRepository: github.com/roy/hyperlattice\n\n> Hi";

it("continues a handoff as a draft in your own copy", async () => {
  setMessages(SAM, [message("m1", handoffText({ note: "", brief, thread: theirs }), 5)]);
  await using screen = await render(<Talk />, { router: "/messages" });
  await expect.element(page.getByRole("heading", { name: "Handoff" })).toBeVisible();
  await userEvent.click(button("Continue in my project"));
  await expect.element(page.getByText(/^At \/draft\//)).toBeVisible();
  const { draft, prompt } = opened(screen);
  expect(draft).toMatchObject({ environmentId: "here", projectId: "p1" });
  expect(prompt).toMatch(/^Handoff from Sam Okafor\. .*\n\n> Thread: Rewrite/);
});

it("opens the thread of a handoff if it is on a device of its sender", async () => {
  setMessages(SAM, [message("m1", handoffText({ note: "", brief, thread: theirs }), 5)]);
  await using _ = await render(<Talk />, { router: "/messages" });
  await userEvent.click(button("Open the thread"));
  await expect.element(page.getByText("At /sam-mac/t2")).toBeVisible();
});

it("asks for a project when none is the same repository", async () => {
  const elsewhere = handoffText({ note: "", brief: "Repository: github.com/x/y", thread: mine });
  setMessages(SAM, [message("m1", elsewhere, 5)]);
  await using screen = await render(<Talk />, { router: "/messages" });
  // The link names a thread that is not on a device of Sam's.
  await expect.element(button("Continue in my project")).toBeVisible();
  await expect.element(button("Open the thread")).not.toBeInTheDocument();
  await userEvent.click(button("Continue in my project"));
  await expect.element(button(/field-guide/)).not.toBeInTheDocument();
  await userEvent.click(button(/^notes/));
  await expect.element(page.getByText(/^At \/draft\//)).toBeVisible();
  expect(opened(screen).draft).toMatchObject({ environmentId: "here", projectId: "p22" });
});

it("adds a suggestion to what is in the composer already", async () => {
  start(["t1"]);
  useComposerDraftStore.getState().setPrompt(mine, "My own words");
  setMessages(SAM, [message("m1", suggestionText(mine, "A false title", "Check the cookie")!, 5)]);
  await using screen = await render(<Talk />, { router: "/messages" });
  await expect
    .element(page.getByRole("heading", { name: "Suggestion for Fix the login redirect" }))
    .toBeVisible();
  await userEvent.click(button("Put in the composer"));
  expect(useComposerDraftStore.getState().getComposerDraft(mine)?.prompt).toBe(
    "My own words\n\nCheck the cookie",
  );
  expect(screen.router?.state.location.pathname).toBe("/here/t1");
});

it("shows a suggestion as text when its sender may not see the thread, or there is none", async () => {
  const unknown = { ...mine, threadId: "gone" } as ScopedThreadRef;
  setMessages(SAM, [
    message("m1", suggestionText(mine, "Guess one", "Hidden thread")!, 6),
    message("m2", suggestionText(unknown, "Guess two", "No thread")!, 5),
    message("m3", suggestionText(theirs, "Guess three", "Their own thread")!, 4),
  ]);
  await using _ = await render(<Talk />, { router: "/messages" });
  await expect.element(page.getByText("Their own thread")).toBeVisible();
  await expect.element(page.getByText("Suggestion for a thread").first()).toBeVisible();
  await expect.element(button("Put in the composer")).not.toBeInTheDocument();
});

it("lets someone who only watches write to the owner", async () => {
  const sources = {
    lender: { name: "Sam Okafor", guest: true },
    missing: null,
    clone: null,
    startOwn: () => {},
  } as unknown as Parameters<typeof WatchingBar>[0]["sources"];
  await using _ = await render(<WatchingBar sources={sources} thread={theirs} />);
  await userEvent.click(button("Suggest a message"));
  await expect.element(button("Send")).toBeDisabled();
  await userEvent.fill(field("Suggestion for Sam"), "😀".repeat(3001));
  await expect.element(page.getByText("1 character too long")).toBeVisible();
  await expect.element(button("Send")).toBeDisabled();
  await userEvent.fill(field("Suggestion for Sam"), "😀".repeat(3000));
  await expect.element(button("Send")).toBeEnabled();
  await userEvent.fill(field("Suggestion for Sam"), "Use WebGL");
  await userEvent.click(button("Send"));
  await vi.waitFor(() => expect(told()).toHaveLength(1));
  expect(told()[0]?.params).toMatchObject({
    person: SAM,
    text: suggestionText(theirs, "Rewrite the map tiles", "Use WebGL"),
  });
  await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
});
