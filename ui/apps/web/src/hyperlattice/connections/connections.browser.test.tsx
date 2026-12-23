import "../../index.css";

import type { EnvironmentId, McpServerConfig } from "@t3tools/contracts";
import * as Cause from "effect/Cause";
import { StrictMode, useState } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";

type Save = {
  environmentId: string;
  input: { patch: { mcpServers: Record<string, McpServerConfig> } };
};
const here = "here" as EnvironmentId;
const world = {
  saved: [] as Save[],
  signIns: [] as string[],
  failure: null as string | null,
  /** Tells the settings page what the environment has now. */
  publish: (() => {}) as (more: Record<string, McpServerConfig>) => void,
};

vi.mock("../../state/use-atom-command", () => ({
  useAtomCommand: () => async (save: Save) => {
    world.saved.push(save);
    if (world.failure !== null) {
      return { _tag: "Failure", cause: Cause.fail(new Error(world.failure)) };
    }
    world.publish(save.input.patch.mcpServers);
    return { _tag: "Success", value: null };
  },
}));

const { PopularServices } = await import("./PopularServices");
const { services } = await import("./services");

function Settings({ has = {}, gateway = true }: { has?: object; gateway?: boolean }) {
  const [servers, setServers] = useState(has as Record<string, McpServerConfig>);
  world.publish = (more) => setServers((before) => ({ ...before, ...more }));
  return (
    <StrictMode>
      <div className="mx-auto max-w-3xl bg-background p-6 text-foreground">
        <PopularServices
          environmentId={here}
          servers={servers}
          canSignIn={gateway}
          onAdded={(name) => world.signIns.push(name)}
        />
      </div>
    </StrictMode>
  );
}

const button = (name: string) => page.getByRole("button", { name, exact: true });
const at = (url: string) => ({ enabled: true, transport: { type: "http", url, headers: [] } });

beforeEach(async () => {
  await page.viewport(1000, 800);
  Object.assign(world, { saved: [], signIns: [], failure: null });
});

it("offers every service and adds none by itself", async () => {
  await using _ = await render(<Settings />);
  for (const { name, about } of services) {
    await expect.element(button(`Add ${name}`)).toBeVisible();
    await expect.element(page.getByText(about)).toBeVisible();
  }
  await expect.element(page.getByText(/Every agent in this environment gets/)).toBeVisible();
  expect(page.getByRole("link", { name: "Open Labs" }).elements()).toHaveLength(0);
  expect(world.saved).toEqual([]);
});

it("adds one with the keyboard, asks for its sign-in and keeps the place", async () => {
  await using _ = await render(<Settings />);
  (button("Add Linear").element() as HTMLElement).focus();
  await userEvent.keyboard("{Enter}");
  const done = button("Linear is added");
  await expect.element(done).toHaveFocus();
  await expect.element(done).toHaveAttribute("aria-disabled", "true");
  await userEvent.keyboard("{Enter}");
  expect(world.saved).toEqual([
    {
      environmentId: "here",
      input: { patch: { mcpServers: { linear: at("https://mcp.linear.app/mcp") } } },
    },
  ]);
  expect(world.signIns).toEqual(["linear"]);
  await expect.element(button("Add Notion")).toHaveAttribute("aria-disabled", "false");
});

it("knows a service by its address, and never replaces a server with its name", async () => {
  await using _ = await render(
    <Settings
      has={{
        notes: at("https://mcp.notion.com/mcp"),
        linear: at("https://linear.example.com/mcp"),
      }}
    />,
  );
  await expect.element(button("Notion is added")).toBeVisible();
  await userEvent.click(button("Add Linear"));
  await expect.element(button("Linear is added")).toBeVisible();
  expect(world.signIns).toEqual(["linear-2"]);
  expect(world.saved.map(({ input }) => Object.keys(input.patch.mcpServers))).toEqual([
    ["linear-2"],
  ]);
});

it("says what went wrong, and lets you try again", async () => {
  world.failure = "Settings are read-only.";
  await using _ = await render(<Settings />);
  await userEvent.click(button("Add Sentry"));
  await expect.element(page.getByRole("alert")).toHaveTextContent("Settings are read-only.");
  expect(world.signIns).toEqual([]);
  world.failure = null;
  await userEvent.click(button("Add Sentry"));
  await expect.element(button("Sentry is added")).toBeVisible();
  expect(page.getByRole("alert").elements()).toHaveLength(0);
});

it("says where to allow sign-ins while they are off", async () => {
  await using _ = await render(<Settings gateway={false} />);
  await expect
    .element(page.getByRole("link", { name: "Open Labs" }))
    .toHaveAttribute("href", "/settings/labs?machine=here#mcp-gateway-beta");
});

it("fits a narrow window", async () => {
  await page.viewport(360, 800);
  await using _ = await render(<Settings />);
  await expect.element(button("Add Stripe")).toBeInTheDocument();
  expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(360);
});
