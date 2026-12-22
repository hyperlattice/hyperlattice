import "../../index.css";

import { useLocation } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { calls, install, message, primary, reset, setMessages, world } from "../people/testWorld";
import type { MessageId } from "./talks";

vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironments: () => ({ isReady: true, environments: world.environments }),
  useEnvironmentProvidersIgnoringCheckedAt: () => world.providers,
  usePrimaryEnvironmentId: () => primary,
}));
vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useProjects: () => world.projects,
  useQuietThreadShells: () =>
    world.threads.map((thread) => ({ ...thread, updatedAt: "2026-12-22T10:00:00Z" })),
}));

install();
const { People } = await import("../People");
const { MessagesPage } = await import("./MessagesPage");
const { SidebarProvider } = await import("../../components/ui/sidebar");

const SAM = "person-Sam Okafor";
const ANA = "person-Ana";
const id = (value: string) => value as MessageId;

function App(): ReactNode {
  const { pathname, search } = useLocation();
  return (
    <SidebarProvider>
      <div className="flex h-dvh w-full bg-background text-foreground">
        <div className="w-64 shrink-0 bg-sidebar text-sidebar-foreground">
          <People
            excluded={new Set()}
            onFilter={() => {}}
            onNewThread={() => {}}
            onOpenThread={() => {}}
            active={null}
          />
        </div>
        {pathname === "/messages" ? <MessagesPage search={search as object} /> : <p>Elsewhere</p>}
      </div>
    </SidebarProvider>
  );
}

const field = (name: string) => page.getByRole("textbox", { name });

beforeEach(async () => {
  await page.viewport(1280, 800);
  reset();
  setMessages(ANA, []);
  setMessages(SAM, [
    message("m1", "Can you look at the **map tiles**?", 60, { mine: true }),
    message("m2", "They flicker when I zoom", 59, { mine: true }),
    message("r1", "On it", 40, { reply_to: id("m2") }),
    message("m3", "Pushed a fix:\n\n- cache the tile\n- `redraw()` once", 20, { read: false }),
  ]);
});

it("starts from someone's menu, and shows who wrote to you", async () => {
  await using _ = await render(<App />, { router: "/" });
  const sam = page.getByRole("button", { name: /^Sam Okafor, .*1 unread/ });
  await expect.element(sam).toBeVisible();
  await userEvent.click(sam, { button: "right" });
  await userEvent.click(page.getByRole("menuitem", { name: "Message" }));
  await expect.element(page.getByRole("heading", { name: "Sam Okafor" })).toBeVisible();
  await expect.element(page.getByText("They flicker when I zoom")).toBeVisible();
  await expect.element(page.getByText("New", { exact: true })).toBeVisible();
  await expect.element(page.getByRole("button", { name: /1 reply/ })).toBeVisible();
  // Reading it takes it off the count, and the line stays where it was.
  window.dispatchEvent(new Event("focus"));
  await vi.waitFor(() =>
    expect(calls).toContainEqual({ method: "heard", params: { messages: ["m3"] } }),
  );
  await expect.element(sam).not.toBeInTheDocument();
  await expect.element(page.getByText("New", { exact: true })).toBeVisible();
});

it("sends with Enter, and says when it waits", async () => {
  await using _ = await render(<App />, { router: `/messages?with=${encodeURIComponent(SAM)}` });
  await userEvent.fill(field("Message Sam"), "Thanks!");
  await userEvent.keyboard("{Shift>}{Enter}{/Shift}Works");
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect(calls).toContainEqual({
      method: "tell",
      params: { person: SAM, id: expect.any(String), text: "Thanks!\nWorks", reply_to: null },
    }),
  );
  await expect.element(page.getByText("Waiting for Sam Okafor to come online")).toBeVisible();
  await expect.element(field("Message Sam")).toHaveValue("");
  await userEvent.keyboard("{Enter}");
  expect(calls.filter(({ method }) => method === "tell")).toHaveLength(1);
});

it("answers in a thread beside the conversation", async () => {
  await using _ = await render(<App />, { router: `/messages?with=${encodeURIComponent(SAM)}` });
  await userEvent.click(page.getByRole("button", { name: /1 reply/ }));
  const thread = page.getByRole("region", { name: "Thread" });
  await expect.element(thread.getByText("On it")).toBeVisible();
  await userEvent.fill(field("Reply"), "Great");
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect(calls).toContainEqual({
      method: "tell",
      params: { person: SAM, id: expect.any(String), text: "Great", reply_to: "m2" },
    }),
  );
  await expect.element(page.getByRole("button", { name: /2 replies/ })).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await expect.element(thread).not.toBeInTheDocument();
});

it("links one of your threads", async () => {
  await using _ = await render(<App />, { router: `/messages?with=${encodeURIComponent(SAM)}` });
  await userEvent.click(page.getByRole("button", { name: "Link a thread" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Fix the login redirect" }));
  await expect
    .element(page.getByRole("button", { name: "Remove Fix the login redirect" }))
    .toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Send" }));
  await vi.waitFor(() =>
    expect(calls.at(-1)?.params?.text).toMatch(/^\[Fix the login redirect\]\(.*here\/t1\)$/),
  );
});

it("keeps what you wrote when it can't be sent or you look elsewhere", async () => {
  await using _ = await render(<App />, { router: `/messages?with=${encodeURIComponent(SAM)}` });
  const internals = (window as unknown as { __TAURI_INTERNALS__: { invoke: unknown } })
    .__TAURI_INTERNALS__;
  const working = internals.invoke as (...args: unknown[]) => Promise<unknown>;
  let failed = "";
  internals.invoke = (command: string, args: { call?: (typeof calls)[number] }) => {
    if (args.call?.method !== "tell") return working(command, args);
    failed = String(args.call.params?.id);
    return Promise.reject(new Error("The disk is full."));
  };
  await userEvent.fill(field("Message Sam"), "Hello again");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByText("The disk is full.")).toBeVisible();
  internals.invoke = working;
  await userEvent.click(page.getByRole("button", { name: "New message" }));
  await userEvent.click(page.getByRole("button", { name: /^Ana/ }).last());
  await expect.element(field("Message Ana")).toHaveValue("");
  await userEvent.click(page.getByRole("button", { name: /^Sam Okafor \d*m/ }));
  await expect.element(field("Message Sam")).toHaveValue("Hello again");
  expect(failed).not.toBe("");
});

it("deletes a conversation after asking", async () => {
  await using _ = await render(<App />, { router: `/messages?with=${encodeURIComponent(SAM)}` });
  await userEvent.click(page.getByRole("button", { name: "Conversation options" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Delete conversation…" }));
  expect(calls).not.toContainEqual(expect.objectContaining({ method: "end_talk" }));
  await userEvent.click(page.getByRole("button", { name: "Delete", exact: true }));
  await vi.waitFor(() =>
    expect(calls).toContainEqual({ method: "end_talk", params: { person: SAM } }),
  );
  await expect.element(page.getByText("Who do you want to write to?")).toBeVisible();
});

it("still shows messages of someone who left, but sends nothing", async () => {
  setMessages("person-gone", [message("g1", "Bye", 600)]);
  await using _ = await render(<App />, { router: "/messages?with=person-gone" });
  await expect.element(page.getByText("Bye", { exact: true })).toBeVisible();
  await expect.element(field("Message Someone")).toBeDisabled();
  setMessages("person-gone", []);
});
