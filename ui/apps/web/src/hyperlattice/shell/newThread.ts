import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import type { ScopedProjectRef } from "@t3tools/contracts";
import type { AnyRouter } from "@tanstack/react-router";

import { useComposerDraftStore } from "../../composerDraftStore";
import { readThreadShell } from "../../state/entities";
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
