import "../../index.css";
import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import {
  DEFAULT_SERVER_SETTINGS,
  type EnvironmentId,
  type ProjectId,
  type ServerConfig,
} from "@t3tools/contracts";
import { type AnyRouter, useLocation, useRouter } from "@tanstack/react-router";
import { StrictMode } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { install, primary, provider, reset, resetApps, world } from "../people/testWorld";

vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironments: () => ({ isReady: true, environments: world.environments }),
  useEnvironmentProvidersIgnoringCheckedAt: () => world.providers,
  usePrimaryEnvironmentId: () => primary,
  readPrimaryEnvironmentId: () => primary,
  readEnvironment: (id: string) =>
    world.environments.find(({ environmentId }) => environmentId === id) ?? null,
}));
vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useProjects: () => world.projects,
  readProjects: () => world.projects,
  readProject: (ref: { environmentId: string; projectId: string }) =>
    world.projects.find(
      ({ environmentId, id }) => environmentId === ref.environmentId && id === ref.projectId,
    ) ?? null,
  useQuietThreadShells: () => world.threads,
  useAllEnvironmentShellsBootstrapped: () => true,
}));

install();
const { Launcher } = await import("./Launcher");
const { searchFor, startSearch } = await import("./newThread");
const { useLaunchTerminal } = await import("./launch");
const { createNewThreadHandler } = await import("../../hooks/useHandleNewThread");
const { useComposerDraftStore } = await import("../../composerDraftStore");
const { startNewThreadFromContext } = await import("../../lib/chatThreadActions");
const { startWorkspaceFocusIn } = await import("../../lib/workspaceFocus");
const { SidebarProvider } = await import("../../components/ui/sidebar");

const draftOn = (path: string) => {
  const id = /^\/draft\/(.+)$/.exec(path)?.[1];
  if (id === undefined) return null;
  const { draftThreadsByThreadKey, draftsByThreadKey } = useComposerDraftStore.getState();
  return { id, session: draftThreadsByThreadKey[id]!, composer: draftsByThreadKey[id]! };
};

const run = vi.fn(async () => {});
let router: AnyRouter;
function App() {
  router = useRouter();
  const { pathname, search } = useLocation();
  const session = draftOn(pathname)?.session;
  useLaunchTerminal(
    session ? { environmentId: session.environmentId, threadId: session.threadId } : null,
    true,
    run,
  );
  return (
    <StrictMode>
      <SidebarProvider>
        {pathname === "/" ? (
          <Launcher search={startSearch(search as Record<string, unknown>)} />
        ) : (
          <p>A draft</p>
        )}
      </SidebarProvider>
    </StrictMode>
  );
}

const agents = () => page.getByRole("region", { name: "Start with" });
const agent = (name: string) => agents().getByRole("button", { name, exact: true });
const ref = (environment: string, project: string) =>
  scopeProjectRef(environment as EnvironmentId, project as ProjectId);
const opened = async () => {
  await expect.element(page.getByText("A draft")).toBeVisible();
  return draftOn(router.state.location.pathname)!;
};

const driverOf: Record<string, string> = {
  claude_work: "claudeAgent",
  missing: "codex",
  broken: "codex",
};

beforeEach(async () => {
  await page.viewport(1100, 900);
  reset((next) => {
    const instances = ["claudeAgent", "codex", "cursor", "claude_work", "missing", "broken"];
    Object.assign(next.environments[0]!, {
      serverConfig: {
        settings: {
          ...DEFAULT_SERVER_SETTINGS,
          providerInstances: Object.fromEntries(
            instances.map((id) => [id, { driver: driverOf[id] ?? id, enabled: true }]),
          ),
        },
        environment: { platform: { os: "windows" } },
      } as unknown as ServerConfig,
    });
    (next.providers.get(primary) as unknown[]).push(
      provider("missing", "codex", { displayName: "Not here", installed: false, status: "error" }),
      provider("broken", "codex", { displayName: "Broken", status: "error" }),
    );
  });
  resetApps();
  run.mockClear();
  localStorage.clear();
  useComposerDraftStore.setState(useComposerDraftStore.getInitialState(), true);
});

it("lists only agents that work here, and offers a sign-in for the others", async () => {
  await using _ = await render(<App />, { router: "/" });
  await expect.element(agent("Claude")).toBeVisible();
  await expect.element(agents().getByText("Claude Max · roy@example.com")).toBeVisible();
  expect(
    [...document.querySelectorAll("[data-start]")].map((row) => row.getAttribute("aria-label")),
  ).toEqual(["Claude", "Codex", "Cursor", "Sign in to Claude Work", "Terminal"]);
  await userEvent.click(agent("Sign in to Claude Work"));
  expect(router.state.location.pathname).toBe("/settings/providers");
  expect(router.state.location.search).toEqual({
    environmentId: primary,
    instanceId: "claude_work",
  });
});

it("says that it is still looking", async () => {
  reset((next) => Object.assign(next, { providers: new Map() }));
  await using _ = await render(<App />, { router: "/" });
  await expect.element(page.getByText("Looking for your agents…")).toBeVisible();
});

it("opens a thread in the chosen project with the chosen agent", async () => {
  await using _ = await render(<App />, { router: "/" });
  const project = page.getByRole("combobox", { name: "Project" });
  // Someone else's projects are no place to start unasked.
  expect(project.element().textContent).not.toContain("garden-planner");
  await userEvent.selectOptions(project, "here p22");
  await userEvent.click(agent("Codex"));
  const { session, composer } = await opened();
  expect(session).toMatchObject({ environmentId: primary, projectId: "p22" });
  expect(composer).toMatchObject({ activeProvider: "codex", modelSelectionExplicit: true });
  expect(composer.modelSelectionByProvider[composer.activeProvider!]?.model).toBeTruthy();
});

it("goes on with the last agent on Enter, and to the next one with the arrow keys", async () => {
  const stop = startWorkspaceFocusIn(document);
  try {
    useComposerDraftStore
      .getState()
      .setStickyModelSelection({ instanceId: "codex", model: "gpt-x" } as never);
    await using _ = await render(<App />, { router: "/" });
    await expect.element(agent("Codex")).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    await expect.element(agent("Cursor")).toHaveFocus();
    await userEvent.keyboard("{ArrowUp}{Enter}");
    expect((await opened()).composer.activeProvider).toBe("codex");
  } finally {
    stop();
  }
});

it("gives an empty draft the new agent, and keeps one with text as it is", async () => {
  await using _ = await render(<App />, { router: "/?environment=here&project=p1" });
  await userEvent.click(agent("Codex"));
  const first = await opened();
  await router.navigate({ to: "/", search: searchFor(ref("here", "p1")) });
  await userEvent.click(agent("Claude"));
  const second = await opened();
  expect(second.id).toBe(first.id);
  expect(second.composer.activeProvider).toBe("claudeAgent");

  useComposerDraftStore.getState().setPrompt(second.id as never, "Fix the login");
  await router.navigate({ to: "/", search: searchFor(ref("here", "p1")) });
  await userEvent.click(agent("Codex"));
  await vi.waitFor(() => expect(router.state.location.pathname).not.toBe("/"));
  const third = await opened();
  expect(third.id).not.toBe(second.id);
  expect(third.composer.activeProvider).toBe("codex");
  expect(draftOn(`/draft/${second.id}`)).toMatchObject({
    session: { projectId: "p1" },
    composer: { prompt: "Fix the login", activeProvider: "claudeAgent" },
  });
});

it("sends every plain request for a thread to the choice, with its project", async () => {
  await using _ = await render(<App />, { router: "/elsewhere" });
  const newThread = createNewThreadHandler(router);
  await startNewThreadFromContext({
    activeDraftThread: null,
    activeThread: { environmentId: primary, projectId: "p22" as ProjectId },
    defaultProjectRef: null,
    handleNewThread: newThread,
  });
  expect(router.state.location.href).toBe("/?environment=here&project=p22");
  await expect.element(page.getByRole("combobox", { name: "Project" })).toHaveValue("here p22");
  expect(useComposerDraftStore.getState().draftThreadsByThreadKey).toEqual({});

  // Someone else's copy would draw on their AI unasked, so your own one goes first.
  expect(await newThread(ref("sam-mac", "s1"))).toBeNull();
  expect(router.state.location.search).toEqual({ environment: "here", project: "p1" });

  // What already says more than that goes straight to its draft.
  const draft = await newThread(ref("here", "p1"), { prompt: "Look at this" });
  expect(router.state.location.pathname).toBe(`/draft/${draft?.draftId}`);
});

it("says whose agents they are on someone else's device", async () => {
  await using _ = await render(<App />, { router: "/?environment=sam-mac&project=s22" });
  await expect
    .element(page.getByText("On Sam's MacBook Pro, with Sam Okafor's usage."))
    .toBeVisible();
  await expect.element(agent("Claude")).toBeVisible();
  expect(agent("Terminal").elements()).toHaveLength(0);
  expect(page.getByRole("button", { name: "Set up agents" }).elements()).toHaveLength(0);
  await userEvent.click(agent("Claude"));
  expect((await opened()).session).toMatchObject({ environmentId: "sam-mac", projectId: "s22" });
});

it("starts a program in the terminal only if it is really there", async () => {
  await using _ = await render(<App />, { router: "/" });
  await expect.element(agent("Claude in terminal")).toBeVisible();
  // Cursor's agent runs in the server. There is nothing to start in a terminal.
  expect(agent("Cursor in terminal").elements()).toHaveLength(0);
  await userEvent.click(agent("Claude in terminal"));
  await vi.waitFor(() => expect(run).toHaveBeenCalledTimes(1));
  expect(run).toHaveBeenCalledWith(
    expect.objectContaining({ command: "claude" }),
    expect.objectContaining({ preferNewTerminal: true }),
  );
  await router.navigate({ to: "/" });
  await userEvent.click(agent("Terminal"));
  await vi.waitFor(() => expect(run).toHaveBeenCalledTimes(2));
  expect(run).toHaveBeenLastCalledWith(expect.objectContaining({ command: "" }), expect.anything());
});
