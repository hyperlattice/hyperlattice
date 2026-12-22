import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId } from "@t3tools/contracts";

import { DraftId, useComposerDraftStore } from "../../composerDraftStore";
import { moveDraftToProject } from "../../lib/moveDraftToProject";
import { ownProjectLike } from "./owners";

/** Forgetting an environment deletes its drafts, so what you wrote goes to your own copy first. */
export function bringDraftsHome(environmentId: EnvironmentId) {
  const drafts = Object.entries(useComposerDraftStore.getState().draftThreadsByThreadKey);
  for (const [key, draft] of drafts) {
    if (draft.environmentId !== environmentId) continue;
    const own = ownProjectLike(scopeProjectRef(environmentId, draft.projectId));
    if (own) moveDraftToProject(DraftId.make(key), own);
  }
}
