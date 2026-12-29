import "../../index.css";

import { type ReactNode, useState } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { calls, install, primary, reset, world } from "./testWorld";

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
}));

install();
const { People } = await import("../People");
const { SidebarProvider } = await import("../../components/ui/sidebar");

const started = vi.fn();
const openedThread = vi.fn();
const filtered = vi.fn();

function Harness(): ReactNode {
  const [excluded, setExcluded] = useState<ReadonlySet<never>>(new Set());
  return (
    <SidebarProvider>
      <div style={{ width: 260 }}>
        <People
          excluded={excluded}
          onFilter={(next) => {
            filtered([...next].toSorted());
            setExcluded(next as ReadonlySet<never>);
          }}
          onNewThread={started}
          onOpenThread={openedThread}
          active={null}
        />
      </div>
    </SidebarProvider>
  );
}

const sam = () => page.getByRole("button", { name: /^Sam Okafor/ });
const item = (name: string | RegExp) => page.getByRole("menuitem", { name });

beforeEach(() => {
  reset();
  vi.clearAllMocks();
});

it("opens the same menu with the mouse, Shift+F10 and the Menu key", async () => {
  await using _ = await render(<Harness />);
  const seen: string[][] = [];
  const read = async () => {
    await expect.element(item("Copy name")).toBeVisible();
    seen.push(
      item(/./)
        .elements()
        .map((entry) => entry.textContent ?? ""),
    );
    await userEvent.keyboard("{Escape}");
    await expect.element(item("Copy name")).not.toBeInTheDocument();
  };
  await userEvent.click(sam(), { button: "right" });
  await read();
  for (const key of ["{Shift>}{F10}{/Shift}", "{ContextMenu}"]) {
    (sam().element() as HTMLElement).focus();
    await userEvent.keyboard(key);
    await read();
  }
  expect(seen[0]).toContain("AI they can use…");
  expect(seen[1]).toEqual(seen[0]);
  expect(seen[2]).toEqual(seen[0]);
});

it("shows someone's devices and only their threads, and starts a thread there", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(sam());
  expect(filtered).toHaveBeenLastCalledWith(["ana", "here", "ivo", "max"]);
  await expect.element(page.getByText("Only Sam's threads")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: /^Sam's MacBook Pro/ }));
  expect(started).toHaveBeenCalledWith({ environmentId: "sam-mac", projectId: "s22" });
  // Offline: it opens no thread, but its menu still works.
  const desktop = page.getByRole("button", { name: /^Sam's desktop/ });
  await userEvent.click(desktop, { force: true });
  expect(started).toHaveBeenCalledTimes(1);
  await userEvent.click(desktop, { button: "right", force: true });
  await expect.element(item("New thread, Offline")).toBeDisabled();
  await userEvent.keyboard("{Escape}");
  await userEvent.click(page.getByRole("button", { name: "Show all" }));
  expect(filtered).toHaveBeenLastCalledWith([]);
});

it("applies a switched agent to each of their devices", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(sam(), { button: "right" });
  await userEvent.click(item("AI they can use…"));
  await expect.element(page.getByRole("switch", { name: /^Claude Claude Max/ })).toBeChecked();
  await expect.element(page.getByRole("switch", { name: /^Cursor/ })).toBeDisabled();
  await userEvent.click(page.getByRole("switch", { name: /^Codex/ }));
  await vi.waitFor(() =>
    expect(calls).toEqual([
      {
        method: "share_ai",
        params: { devices: ["sam-mac", "sam-pc"], ai: ["claudeAgent", "codex"] },
      },
    ]),
  );
  await expect.element(page.getByRole("switch", { name: /^Codex/ })).toBeChecked();
});

it("gives a new link no AI unless you turn it on", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(page.getByRole("button", { name: "Add people and devices" }));
  await userEvent.click(page.getByRole("button", { name: "Create link" }));
  await vi.waitFor(() =>
    expect(calls).toEqual([
      { method: "invite_device", params: { access: "guest", ai: [], projects: [], past: false } },
    ]),
  );
});

it("sends no AI along with a link for your own device", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(page.getByRole("button", { name: "Add people and devices" }));
  await userEvent.click(page.getByRole("switch", { name: /^Codex/ }));
  await userEvent.click(page.getByRole("radio", { name: "My own device" }));
  await userEvent.click(page.getByRole("button", { name: "Create link" }));
  await vi.waitFor(() =>
    expect(calls).toEqual([
      { method: "invite_device", params: { access: "owner", ai: [], projects: [], past: false } },
    ]),
  );
});

it("accepts a link with the access and AI chosen for the other side", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(page.getByRole("button", { name: "Add people and devices" }));
  await userEvent.click(page.getByRole("button", { name: "I have a link" }));
  await userEvent.fill(page.getByRole("textbox", { name: "Link" }), "hyperlattice://join/abc");
  await expect.element(page.getByText(/Your own AI comes with you: Claude, Codex/)).toBeVisible();
  await userEvent.click(page.getByRole("checkbox"));
  await userEvent.click(page.getByRole("switch", { name: /^Codex/ }));
  await userEvent.click(page.getByRole("button", { name: "Connect", exact: true }));
  await vi.waitFor(() =>
    expect(calls).toContainEqual({
      method: "accept_invite",
      params: { link: "hyperlattice://join/abc", gives: "guest", ai: ["codex"] },
    }),
  );
});

it("opens a working thread from the card", async () => {
  await using _ = await render(<Harness />);
  await userEvent.hover(sam());
  await userEvent.click(page.getByRole("button", { name: "Rewrite the map tiles" }));
  expect(openedThread).toHaveBeenCalledWith(
    expect.objectContaining({ environmentId: "sam-mac", threadId: "t2" }),
  );
});

it("offers adding, pooling and pausing on the empty area, and does what was chosen", async () => {
  await using _ = await render(<Harness />);
  const heading = page.getByRole("heading", { name: "People" });
  await userEvent.click(heading, { button: "right" });
  await expect.element(item("Add people and devices…")).toBeVisible();
  await expect.element(item("Shared skills and themes…")).toBeVisible();
  await userEvent.click(item("Pause sharing"));
  await vi.waitFor(() => expect(calls).toEqual([{ method: "pause", params: { paused: true } }]));
  await expect.element(page.getByText("Sharing is paused")).toBeVisible();

  await userEvent.click(page.getByRole("button", { name: /^You,/ }), { button: "right" });
  await expect.element(item("Resume sharing")).toBeVisible();
  await userEvent.click(item("Edit your profile…"));
  await expect.element(page.getByRole("dialog", { name: "Edit your profile" })).toBeVisible();
});

it("resizes a profile picture, shows it on your tile and restores your initial on removal", async () => {
  await using _ = await render(<Harness />);
  const you = page.getByRole("button", { name: /^You,/ });
  await userEvent.click(you, { button: "right" });
  await userEvent.click(item("Edit your profile…"));
  await expect.element(page.getByRole("button", { name: "Add picture" })).toBeEnabled();
  const input = document.querySelector<HTMLInputElement>('input[aria-label="Profile picture"]')!;
  const choose = (file: File) => {
    const transfer = new DataTransfer();
    transfer.items.add(file);
    input.files = transfer.files;
    input.dispatchEvent(new Event("change", { bubbles: true }));
  };
  choose(new File(["not an image"], "invalid.png", { type: "image/png" }));
  await expect.element(page.getByText(/Couldn’t read this picture/)).toBeVisible();
  expect(calls).toEqual([]);

  const canvas = document.createElement("canvas");
  canvas.width = 500;
  canvas.height = 300;
  const png = await new Promise<Blob>((resolve) => canvas.toBlob((blob) => resolve(blob!)));
  choose(new File([png], "profile.png", { type: "image/png" }));
  const tile = document.querySelector('[aria-label^="You,"]')!;
  await vi.waitFor(() => expect(tile.querySelector("img")?.naturalWidth).toBe(192));
  expect(tile.querySelector("img")?.naturalHeight).toBe(192);
  expect(calls.filter(({ method }) => method === "picture")).toHaveLength(1);
  await userEvent.click(page.getByRole("button", { name: "Remove picture" }));
  await vi.waitFor(() => expect(tile.querySelector("img")).toBeNull());
  await expect.element(page.getByRole("button", { name: "Add picture" })).toHaveFocus();
  expect(tile.querySelector("text")?.textContent).toBe("R");
  expect(calls.at(-1)).toEqual({ method: "set_picture", params: { picture: null } });
});

it("keeps pictures distinct for people with the same name", async () => {
  reset(({ links, pictures }) => {
    links.devices[2]!.person.name = "Sam Okafor";
    links.pictures = { "person-Sam Okafor": "sam" };
    pictures.set("sam", document.createElement("canvas").toDataURL());
  });
  await using _ = await render(<Harness />);
  await vi.waitFor(() => {
    expect(sam().elements()).toHaveLength(2);
    expect(sam().elements().filter((tile) => tile.querySelector("img"))).toHaveLength(1);
  });
});

it("disconnects every device of a person", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(sam(), { button: "right" });
  await userEvent.click(item("Disconnect…"));
  await userEvent.click(page.getByRole("button", { name: "Disconnect", exact: true }));
  await vi.waitFor(() =>
    expect(calls).toEqual([
      { method: "unlink", params: { device: "sam-mac" } },
      { method: "unlink", params: { device: "sam-pc" } },
    ]),
  );
});

const SECRETS = /anything secret in them/;

it("says what lending an agent means, before it is lent", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(page.getByRole("button", { name: "Add people and devices" }));
  await expect.element(page.getByText(/they only watch/)).toBeInTheDocument();
  await userEvent.click(page.getByRole("switch", { name: /^Codex/ }));
  await expect.element(page.getByText(/counts against your limits/)).toBeVisible();
  await expect.element(page.getByText(/without asking you/)).toBeVisible();
  await expect.element(page.getByText(/other files on this computer/)).toBeVisible();
  await expect.element(page.getByText(/may not allow/)).toBeInViewport({ ratio: 1 });
});

it("warns about secrets where projects are shared, and repeats what the link shares", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(page.getByRole("button", { name: "Add people and devices" }));
  expect(page.getByText(SECRETS).elements()).toHaveLength(0);
  await userEvent.click(page.getByRole("checkbox", { name: "notes" }));
  await expect.element(page.getByText(SECRETS)).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Create link" }));
  await expect.element(page.getByText("They see new threads in notes.")).toBeVisible();
  await expect.element(page.getByText("They can use nothing, they only watch.")).toBeVisible();
});

it("offers sharing without a right click", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(sam());
  await userEvent.click(page.getByRole("button", { name: "Share projects with Sam" }));
  await expect.element(page.getByRole("dialog", { name: "Share with Sam" })).toBeVisible();
  await expect.element(page.getByText(SECRETS)).toBeVisible();
});

it("says what comes next after joining", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(page.getByRole("button", { name: "Add people and devices" }));
  await userEvent.click(page.getByRole("button", { name: "I have a link" }));
  await userEvent.fill(page.getByRole("textbox", { name: "Link" }), "hyperlattice://join/abc");
  await userEvent.click(page.getByRole("button", { name: "Connect", exact: true }));
  await expect.element(page.getByText("You're connected with Sam Okafor")).toBeVisible();
  await expect.element(page.getByText(/Click Sam under People/)).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Done" }));
  expect(page.getByRole("dialog").elements()).toHaveLength(0);
});

it("points out two people with the same name", async () => {
  await using _ = await render(<Harness />);
  await userEvent.click(sam());
  expect(page.getByText(/Someone else is also called/).elements()).toHaveLength(0);
  await userEvent.click(page.getByRole("button", { name: "Show all" }));
  reset(({ links }) => {
    links.devices[2]!.person.name = "sam okafor ";
  });
  await using _again = await render(<Harness />);
  await userEvent.click(sam().first());
  await expect.element(page.getByText(/Someone else is also called/).first()).toBeVisible();
});
