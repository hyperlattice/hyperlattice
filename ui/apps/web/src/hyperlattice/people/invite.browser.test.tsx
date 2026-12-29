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
