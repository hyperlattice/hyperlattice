import "../../index.css";
import { useLocation } from "@tanstack/react-router";
import { type ReactNode, StrictMode } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { calls, install, primary, reset, resetApps, shelf, world } from "../people/testWorld";
import type { Area } from "./place";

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
const { AppsPage } = await import("./AppsPage");
const { defaultDestination, useDefaultAde } = await import("./apps");
const { SidebarProvider } = await import("../../components/ui/sidebar");

function App(): ReactNode {
  const { pathname, search } = useLocation();
  return (
    <StrictMode>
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
          {pathname === "/apps" ? <AppsPage search={search as object} /> : <p>Elsewhere</p>}
        </div>
      </SidebarProvider>
    </StrictMode>
  );
}

const sidebar = () => page.getByRole("region", { name: "Apps" });
const row = (name: string | RegExp) => sidebar().getByRole("button", { name });
const item = (name: string | RegExp) => page.getByRole("menuitem", { name });
const asked = (command: string) => shelf.asked.filter((entry) => entry.command === command);
/** Where the window was last told to put an app. */
const placed = (id: string) =>
  asked("place_app").findLast((entry) => entry.id === id)?.area as Area | null | undefined;

beforeEach(async () => {
  await page.viewport(1280, 800);
  reset();
  resetApps();
  useDefaultAde.setState({ id: null });
});

it("only opens matching native sessions in the chosen ADE and keeps a route back", async () => {
  resetApps((next) => {
    next.apps.mine[2]!.threads = true;
  });
  await using screen = await render(<App />, { router: "/apps?app=cursor" });
  await userEvent.click(page.getByRole("button", { name: "App options" }));
  expect(defaultDestination()).toBeNull();
  await userEvent.click(item("Set as default ADE"));
  const nativeId = "12345678-abcd";
  expect(defaultDestination({ appId: null, nativeId })).toBe("/apps?app=cursor");
  const appId = useDefaultAde.getState().id;
  expect(defaultDestination({ appId, nativeId: "../wrong" })).toBe("/apps?app=cursor");
  const path = defaultDestination({ appId, nativeId });
  expect(path).toBe("/apps?app=cursor&thread=12345678-abcd");
  screen.router!.history.push(path!, { adeThread: { path: "/elsewhere", title: "Selected" } });
  await vi.waitFor(() =>
    expect(asked("open_app").at(-1)?.ask).toEqual({ thread: { id: nativeId } }),
  );
  await userEvent.click(page.getByRole("button", { name: "View thread" }));
  await expect.element(page.getByText("Elsewhere")).toBeVisible();
});

it("fits a portrait app, expands it and zooms its webview", async () => {
  await using _ = await render(<App />, { router: "/apps?app=claude" });
  const size = page.getByRole("button", { name: "App size" });
  await userEvent.click(size);
  await userEvent.click(item("9:16"));
  await vi.waitFor(() => {
    const area = placed("claude")!;
    expect(area.width / area.height).toBeCloseTo(9 / 16, 3);
  });
  await userEvent.click(page.getByRole("button", { name: "Expand app" }));
  await userEvent.click(size);
  await userEvent.click(item("Fit available space"));
  await vi.waitFor(() => expect(placed("claude")?.x).toBe(0));
  await userEvent.click(size);
  await userEvent.click(item("Zoom 80%"));
  await vi.waitFor(() => expect(asked("app_action").at(-1)?.action).toEqual({ zoom: 0.8 }));
  await userEvent.click(page.getByRole("button", { name: "Restore app" }));
  await vi.waitFor(() => expect(placed("claude")?.x).toBeGreaterThan(0));
});

it("opens an app beside the sidebar, once, and says whose page it is", async () => {
  await using _ = await render(<App />, { router: "/" });
  await userEvent.click(row(/^Claude/));
  await expect.element(page.getByRole("heading", { name: "Claude" })).toBeVisible();
  await expect.element(page.getByText("claude.example.com")).toBeVisible();
  await expect.element(row(/^Claude Open/)).toHaveAttribute("aria-current", "page");
  // React mounts twice here. A sign-in that works once must not be asked for twice.
  expect(asked("open_app")).toEqual([{ command: "open_app", id: "claude", ask: null }]);

  const slot = document.querySelector("[data-app-slot]")!.getBoundingClientRect();
  const scale = window.devicePixelRatio;
  await vi.waitFor(() =>
    expect(placed("claude")).toEqual({
      x: slot.x * scale,
      y: slot.y * scale,
      width: slot.width * scale,
      height: slot.height * scale,
    }),
  );
  expect(slot.x).toBeGreaterThanOrEqual(256);
  expect(slot.y).toBeGreaterThan(0);
});

it("follows the size of the window", async () => {
  await using _ = await render(<App />, { router: "/apps?app=claude" });
  await vi.waitFor(() => expect(placed("claude")).toBeTruthy());
  const before = placed("claude")!;
  await page.viewport(1000, 600);
  await vi.waitFor(() => {
    expect(placed("claude")!.width).toBeLessThan(before.width);
    expect(placed("claude")!.height).toBeLessThan(before.height);
  });
});

it("makes room for menus and dialogs, then comes back", async () => {
  await using _ = await render(<App />, { router: "/apps?app=claude" });
  await vi.waitFor(() => expect(placed("claude")).toBeTruthy());
  await userEvent.click(page.getByRole("button", { name: "App options" }));
  await expect.element(item("Remove…")).toBeVisible();
  await vi.waitFor(() => expect(placed("claude")).toBeNull());
  await userEvent.keyboard("{Escape}");
  await vi.waitFor(() => expect(placed("claude")).toBeTruthy());

  await userEvent.click(page.getByRole("button", { name: "App options" }));
  await userEvent.click(item("Remove…"));
  await expect.element(page.getByRole("alertdialog", { name: "Remove Claude?" })).toBeVisible();
  await vi.waitFor(() => expect(placed("claude")).toBeNull());
  await userEvent.click(page.getByRole("button", { name: "Cancel" }));
  await vi.waitFor(() => expect(placed("claude")).toBeTruthy());
  expect(asked("forget_app")).toEqual([]);
});

it("hides an app when you go to another one, and keeps it running", async () => {
  await using _ = await render(<App />, { router: "/apps?app=claude" });
  await vi.waitFor(() => expect(placed("claude")).toBeTruthy());
  await userEvent.click(row(/^Orca/));
  await vi.waitFor(() => {
    expect(placed("claude")).toBeNull();
    expect(placed("orca")).toBeTruthy();
  });
  await expect.element(row(/^Claude Open/)).toBeVisible();
  expect(asked("app_action")).toEqual([]);
  // A program's own address says nothing, and may sign in.
  expect(page.getByText("127.0.0.1").elements()).toHaveLength(0);
});

it("steers the page from its toolbar", async () => {
  await using _ = await render(<App />, { router: "/apps?app=claude" });
  for (const name of ["Back", "Forward", "Reload"]) {
    const button = page.getByRole("button", { name, exact: true });
    await expect.element(button).toBeEnabled();
    await userEvent.click(button);
  }
  await userEvent.click(page.getByRole("button", { name: "App options" }));
  await userEvent.click(item("Open in browser"));
  await vi.waitFor(() =>
    expect(asked("app_action").map(({ action }) => action)).toEqual([
      "back",
      "forward",
      "reload",
      "outside",
    ]),
  );
});

it("says why an app did not open, and tries again", async () => {
  resetApps((next) => {
    next.failure = "Orca is already open. Quit it, then try again.";
  });
  await using _ = await render(<App />, { router: "/apps?app=orca" });
  await expect.element(page.getByRole("alert")).toHaveTextContent(shelf.failure!);
  await expect.element(page.getByRole("button", { name: "Reload" })).toBeDisabled();
  shelf.failure = null;
  await userEvent.click(page.getByRole("button", { name: "Try again" }));
  await expect.element(page.getByRole("button", { name: "Reload" })).toBeEnabled();
  expect(page.getByRole("alert").elements()).toHaveLength(0);
});

it("quits an app and what runs in it", async () => {
  await using _ = await render(<App />, { router: "/apps?app=orca" });
  await expect.element(row(/^Orca Open/)).toBeVisible();
  await userEvent.click(row(/^Orca Open/), { button: "right" });
  await userEvent.click(item("Quit, Stops its agents"));
  await vi.waitFor(() =>
    expect(calls).toContainEqual({ method: "quit_app", params: { id: "orca" } }),
  );
  expect(asked("app_action")).toContainEqual({
    command: "app_action",
    id: "orca",
    action: "close",
  });
  await expect.element(page.getByRole("heading", { name: "Your apps" })).toBeVisible();
  // It must not start again by itself.
  expect(asked("open_app")).toHaveLength(1);
});

it("adds an app on offer or a web address, and opens it", async () => {
  await using _ = await render(<App />, { router: "/" });
  await userEvent.click(page.getByRole("button", { name: "Add an app" }));
  await userEvent.click(page.getByRole("button", { name: "Open Devin" }));
  await expect.element(page.getByRole("heading", { name: "Devin" })).toBeVisible();
  await expect.element(row(/^Devin Open/)).toBeVisible();

  await userEvent.click(page.getByRole("button", { name: "Add an app" }));
  const address = page.getByRole("textbox", { name: "Web address" });
  await userEvent.fill(address, "   ");
  await expect.element(page.getByRole("button", { name: "Add", exact: true })).toBeDisabled();
  await userEvent.fill(address, "nonsense");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByRole("alert")).toHaveTextContent("This is not a web address.");
  await expect.element(address).toHaveValue("nonsense");
  await userEvent.fill(address, "  board.example.com  ");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByRole("heading", { name: "board.example.com" })).toBeVisible();
  expect(asked("open_app").map(({ id }) => id)).toEqual(["devin", "web-1"]);
});

it("offers a program that is missing without adding it", async () => {
  await using _ = await render(<App />, { router: "/apps" });
  await expect.element(page.getByRole("button", { name: "Get Other" })).toBeVisible();
  expect(page.getByRole("button", { name: "Open Other" }).elements()).toHaveLength(0);
});

it("opens nothing for a program that was uninstalled", async () => {
  resetApps((next) => {
    next.apps.mine[1]!.installed = false;
  });
  await using _ = await render(<App />, { router: "/apps?app=orca" });
  await expect.element(page.getByText("Orca isn't installed on this computer")).toBeVisible();
  // Without a place to get it from, there is nothing to press.
  expect(page.getByRole("button", { name: "Get Orca" }).elements()).toHaveLength(0);
});

it("removes an app after asking, and leaves its page", async () => {
  await using _ = await render(<App />, { router: "/apps?app=claude" });
  await userEvent.click(row(/^Claude/), { button: "right" });
  await userEvent.click(item("Remove…"));
  expect(asked("forget_app")).toEqual([]);
  await userEvent.click(page.getByRole("button", { name: "Remove", exact: true }));
  await expect.element(page.getByRole("heading", { name: "Your apps" })).toBeVisible();
  expect(asked("forget_app")).toEqual([{ command: "forget_app", id: "claude" }]);
  expect(calls).toContainEqual({ method: "remove_app", params: { id: "claude" } });
  await expect.element(row(/^Claude/)).not.toBeInTheDocument();
});

it("offers to start a terminal again without offering to dock it", async () => {
  resetApps((next) => {
    next.inside = false;
    Object.assign(
      next.apps.mine.find((app) => app.id === "cursor")!,
      {
        id: "claude-code",
        name: "Claude Code",
        terminal: true,
      },
    );
  });
  await using _ = await render(<App />, { router: "/apps?app=claude-code" });
  await expect.element(page.getByText("Started Claude Code in a terminal.")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Open it again" }));
  await vi.waitFor(() => expect(asked("open_app")).toHaveLength(2));
  await userEvent.click(page.getByRole("button", { name: "App options" }));
  await expect.element(item(/^Remove/)).toBeVisible();
  expect(item("Move out").elements()).toHaveLength(0);
});

it("says so when an app opened in the browser", async () => {
  resetApps((next) => {
    next.inside = false;
  });
  await using _ = await render(<App />, { router: "/apps?app=claude" });
  await expect.element(page.getByText("Claude is open in your browser.")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Open it again" }));
  await vi.waitFor(() => expect(asked("open_app")).toHaveLength(2));
});

it("lists the apps on this computer, open ones first, and then web addresses", async () => {
  await using _ = await render(<App />, { router: "/apps" });
  const names = (title: string) =>
    page
      .getByRole("region", { name: title, exact: true })
      .getByRole("button")
      .elements()
      .map((button) => button.textContent);
  await expect.element(page.getByRole("button", { name: "Open Zed" })).toBeVisible();
  expect(names("On this computer")).toEqual([
    "CursorOpen now",
    "DevinOpen now",
    "Orca",
    "Zed",
    "OtherNot installedGet it",
  ]);
  expect(names("Web addresses")).toEqual(["Claudeclaude.example.com"]);
  // Open in its own window, so the sidebar marks it although nothing of it is in here.
  await expect.element(row(/^Cursor Open/)).toBeVisible();
  await expect.element(row(/^Orca$/)).toBeVisible();
});

it("shows a desktop app in here without a browser's buttons, and moves it out again", async () => {
  await using _ = await render(<App />, { router: "/apps?app=cursor" });
  await vi.waitFor(() => expect(placed("cursor")).toBeTruthy());
  for (const name of ["Back", "Forward", "Reload"]) {
    expect(page.getByRole("button", { name, exact: true }).elements()).toHaveLength(0);
  }
  await userEvent.click(page.getByRole("button", { name: "App options" }));
  await expect.element(item("Move out")).toBeVisible();
  for (const name of ["Open in browser", /^Quit/, "Close"]) {
    expect(item(name).elements()).toHaveLength(0);
  }
  await userEvent.click(item("Move out"));
  await expect.element(page.getByText("Cursor is open in its own window.")).toBeVisible();
  expect(asked("app_action")).toEqual([{ command: "app_action", id: "cursor", action: "outside" }]);
  expect(calls.filter(({ method }) => method === "quit_app")).toEqual([]);
  await expect.element(row(/^Cursor Open/)).toBeVisible();

  await userEvent.click(page.getByRole("button", { name: "Show it here" }));
  await vi.waitFor(() => expect(asked("open_app")).toHaveLength(2));
});

it("moves a desktop app out from the sidebar", async () => {
  await using _ = await render(<App />, { router: "/apps?app=cursor" });
  await vi.waitFor(() => expect(placed("cursor")).toBeTruthy());
  await userEvent.click(row(/^Cursor/), { button: "right" });
  expect(item("Reload").elements()).toHaveLength(0);
  await userEvent.click(item("Move out"));
  await expect.element(page.getByRole("heading", { name: "Your apps" })).toBeVisible();
  expect(asked("app_action")).toContainEqual({
    command: "app_action",
    id: "cursor",
    action: "outside",
  });
  expect(asked("open_app")).toHaveLength(1);
});

it("says so when a desktop app stays in its own window", async () => {
  resetApps((next) => {
    next.inside = false;
  });
  await using _ = await render(<App />, { router: "/apps?app=cursor" });
  await expect.element(page.getByText("Cursor is open in its own window.")).toBeVisible();
});

it("starts one new thread in an app that can, and none when you come back", async () => {
  resetApps((next) => {
    next.apps.mine[2]!.starts = true;
  });
  await using screen = await render(<App />, { router: "/apps?app=cursor&start=C%3A%5Cwork" });
  await vi.waitFor(() => expect(placed("cursor")).toBeTruthy());
  await vi.waitFor(() => expect(screen.router!.state.location.href).toBe("/apps?app=cursor"));
  // React mounts twice here, which must not start two.
  expect(asked("open_app")).toEqual([
    { command: "open_app", id: "cursor", ask: { new: { folder: "C:\\work" } } },
  ]);
  await userEvent.click(page.getByRole("button", { name: "New thread in Cursor" }));
  await vi.waitFor(() => expect(asked("open_app")).toHaveLength(2));
  expect(asked("open_app")[1]?.ask).toEqual({ new: { folder: null } });
});

it("asks for a new thread once although you leave and come back while the app opens", async () => {
  let finish = () => {};
  resetApps((next) => {
    next.apps.mine[2]!.starts = true;
    next.ready = new Promise((resolve) => (finish = resolve));
  });
  await using screen = await render(<App />, { router: "/apps?app=cursor&start=" });
  // The address must not ask any more, although the app still opens.
  await vi.waitFor(() => expect(screen.router!.state.location.href).toBe("/apps?app=cursor"));
  screen.router!.history.push("/elsewhere");
  await expect.element(page.getByText("Elsewhere")).toBeVisible();
  screen.router!.history.back();
  await expect.element(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
  const another = page.getByRole("button", { name: "New thread in Cursor" });
  await expect.element(another).toBeDisabled();
  finish();
  await expect.element(another).toBeEnabled();
  expect(asked("open_app").map(({ ask }) => ask)).toEqual([{ new: { folder: null } }]);
});

it("still asks for the new thread when you try again", async () => {
  resetApps((next) => {
    next.apps.mine[2]!.starts = true;
    next.failure = "Cursor did not start.";
  });
  await using _ = await render(<App />, { router: "/apps?app=cursor&start=" });
  await expect.element(page.getByText("Cursor did not start.")).toBeVisible();
  const before = asked("open_app").length;
  shelf.failure = null;
  await userEvent.click(page.getByRole("button", { name: "Try again" }));
  await vi.waitFor(() => expect(placed("cursor")).toBeTruthy());
  expect(asked("open_app")).toHaveLength(before + 1);
  expect(asked("open_app").at(-1)?.ask).toEqual({ new: { folder: null } });
});

it("opens a thread where it is", async () => {
  await using _ = await render(<App />, { router: "/apps?app=cursor&thread=abc" });
  await vi.waitFor(() => expect(asked("open_app")).toHaveLength(1));
  expect(asked("open_app")[0]?.ask).toEqual({ thread: { id: "abc" } });
});
