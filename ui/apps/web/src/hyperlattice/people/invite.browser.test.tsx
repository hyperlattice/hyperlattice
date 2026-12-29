import "../../index.css";

import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { calls, install, primary, reset, world } from "./testWorld";

vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironmentProvidersIgnoringCheckedAt: () => world.providers,
  usePrimaryEnvironmentId: () => primary,
}));
vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useProjects: () => world.projects,
}));

install();
const { PeopleDialog } = await import("../PeopleDialogs");

beforeEach(() => {
  reset();
});

it("previews the invitation and lets you withdraw it without leaving the dialog", async () => {
  await using _ = await render(<PeopleDialog opened={{ kind: "add" }} people={[]} close={vi.fn()} />);
  await expect.element(page.getByText(/Connect for messages only/)).toBeVisible();
  const notes = page.getByRole("checkbox", { name: "notes" });
  await userEvent.click(notes);
  await userEvent.click(page.getByRole("checkbox", { name: /Also show threads/ }));
  await expect.element(page.getByText(/They see all threads in notes/)).toBeVisible();
  await userEvent.click(notes);
  await userEvent.click(notes);
  await userEvent.click(page.getByRole("switch", { name: /^Codex/ }));
  await expect.element(page.getByText(/They see new threads in notes. They can use Codex/)).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Create link" }));
  await userEvent.click(page.getByRole("button", { name: "Withdraw link" }));
  await expect.element(page.getByRole("button", { name: "Create link" })).toBeVisible();
  expect(calls).toContainEqual({ method: "withdraw_invite", params: { id: "invite" } });
});

it("says when the link was used, and no longer offers to withdraw it", async () => {
  await using _ = await render(
    <PeopleDialog opened={{ kind: "add" }} people={[]} close={vi.fn()} />,
  );
  await userEvent.click(page.getByRole("button", { name: "Create link" }));
  await expect.element(page.getByRole("button", { name: "Copy the link" })).toHaveFocus();
  await expect.element(page.getByRole("button", { name: "Withdraw link" })).toBeVisible();
  world.links = { ...world.links, invites: [] };
  document.dispatchEvent(new Event("visibilitychange"));
  await expect.element(page.getByText(/This link was used or has expired/)).toBeVisible();
  expect(page.getByRole("button", { name: "Withdraw link" }).elements()).toHaveLength(0);
  await userEvent.click(page.getByRole("button", { name: "Create another link" }));
  await expect.element(page.getByRole("button", { name: "Create link" })).toBeVisible();
});

it("saves your name with Enter without accepting the invitation", async () => {
  await using _ = await render(
    <PeopleDialog
      opened={{ kind: "join", link: "hyperlattice://join/own" }}
      people={[]}
      close={vi.fn()}
    />,
  );
  await expect.element(page.getByRole("button", { name: /This is my link/ })).toBeEnabled();
  await userEvent.fill(page.getByRole("textbox", { name: "Your name" }), "Royal");
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect(calls).toContainEqual({ method: "introduce", params: { name: "Royal" } }),
  );
  expect(calls.some(({ method }) => method === "accept_invite")).toBe(false);
});

it("clears reciprocal access when the recipient replaces an invitation", async () => {
  await using _ = await render(
    <PeopleDialog opened={{ kind: "join", link: "hyperlattice://join/a" }} people={[]} close={vi.fn()} />,
  );
  await userEvent.click(page.getByRole("checkbox", { name: /Also let them/ }));
  await userEvent.click(page.getByRole("switch", { name: /^Codex/ }));
  await userEvent.fill(page.getByRole("textbox", { name: "Link" }), "hyperlattice://join/b");
  await userEvent.click(page.getByRole("button", { name: "Connect", exact: true }));
  await vi.waitFor(() =>
    expect(calls).toContainEqual({
      method: "accept_invite",
      params: { link: "hyperlattice://join/b", gives: "none", ai: [] },
    }),
  );
});
