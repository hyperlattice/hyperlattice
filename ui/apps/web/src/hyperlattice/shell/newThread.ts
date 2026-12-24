import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ProjectId, ScopedProjectRef } from "@t3tools/contracts";
import type { AnyRouter } from "@tanstack/react-router";

import { useComposerDraftStore } from "../../composerDraftStore";
import { requestWorkspaceFocus } from "../../lib/workspaceFocus";
import { readProject, readThreadShell, waitForProject } from "../../state/entities";
import { resolveThreadRouteTarget } from "../../threadRoutes";

/** The project of the thread on screen, or null on a page that shows none. */
export function projectOnScreen(router: AnyRouter): ScopedProjectRef | null {
  const target = resolveThreadRouteTarget(router.state.matches.at(-1)?.params ?? {});
  if (target === null) return null;
  const drafts = useComposerDraftStore.getState();
  const thread =
    target.kind === "server"
      ? (readThreadShell(target.threadRef) ?? drafts.getDraftThread(target.threadRef))
      : drafts.getDraftSession(target.draftId);
  return thread ? scopeProjectRef(thread.environmentId, thread.projectId) : null;
}

/** The project that the home page starts in. Without one it picks the latest. */
export type StartSearch = { environment?: EnvironmentId; project?: ProjectId };

export const startSearch = (raw: Record<string, unknown>): StartSearch =>
  typeof raw.environment === "string" && typeof raw.project === "string"
    ? { environment: raw.environment as EnvironmentId, project: raw.project as ProjectId }
    : {};

export const searchFor = (project: ScopedProjectRef | null): StartSearch =>
  project ? { environment: project.environmentId, project: project.projectId } : {};

export const focusFirstAgent = () =>
  requestWorkspaceFocus({ area: "home", selector: "[data-workspace-focus-default]" });

/** Every new thread that nothing else has decided starts here, with the choice of an agent. */
export async function chooseAgent(
  router: AnyRouter,
  project: ScopedProjectRef | null,
): Promise<null> {
  // One that was only just made, such as the scratch folder, takes a moment to arrive.
  if (project && readProject(project) === null) {
    await waitForProject(project, 3000).catch(() => undefined);
  }
  await router.navigate({ to: "/", search: searchFor(project) });
  focusFirstAgent();
  return null;
}
