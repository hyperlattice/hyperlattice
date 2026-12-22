import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import { resolveProviderInstanceDisplayName } from "@t3tools/client-runtime/state/provider-instance-display";
import type { EnvironmentProject } from "@t3tools/client-runtime/state/shell";
import type { EnvironmentId, ServerProvider } from "@t3tools/contracts";
import { createContext, useEffect, useRef } from "react";

import { openAddProjectToMachine } from "../../components/AddProjectToMachineDialog";
import type { EnvironmentOption } from "../../components/BranchToolbar.logic";
import { stackedThreadToast, toastManager } from "../../components/ui/toast";
import {
  composerDraftHasNonPromptContent,
  type ComposerThreadTarget,
  type DraftId,
  type DraftSessionState,
  useComposerDraftStore,
} from "../../composerDraftStore";
import { useAddProjectTargets } from "../../hooks/useAddProjectTargets";
import { useNewThreadHandler } from "../../hooks/useHandleNewThread";
import {
  useEnvironments,
  useEnvironmentProvidersIgnoringCheckedAt,
  usePrimaryEnvironmentId,
} from "../../state/environments";
import { useLinks } from "../links";
import { ownerIn, readOwner } from "./owners";
import {
  type Agent,
  type Copy,
  movedNote,
  offered,
  onlyWatches,
  type Place,
  type Sources,
  sourcesFor,
  takenBack,
} from "./sources";

const agentOf = (provider: ServerProvider): Agent => ({
  id: provider.instanceId,
  name: resolveProviderInstanceDisplayName(provider),
});

function useCopies(options: readonly EnvironmentOption[], current: EnvironmentId): Copy[] {
  const { links } = useLinks();
  const { environments } = useEnvironments();
  const primary = usePrimaryEnvironmentId();
  const providers = useEnvironmentProvidersIgnoringCheckedAt();
  const ids = new Set([...options.map(({ environmentId }) => environmentId), current]);
  return [...ids].flatMap((id) => {
    const environment = environments.find(({ environmentId }) => environmentId === id);
    if (!environment) return [];
    const agents = providers
      .get(id)
      ?.filter(({ enabled, installed }) => enabled && installed)
      .map(agentOf);
    return [
      {
        environment: id,
        device: environment.label,
        owner: ownerIn(links, environment),
        here: id === primary,
        online: environment.connection.phase === "connected",
        agents: agents ?? null,
      },
    ];
  });
}

/** The machines that a draft may run on, with whose they are. */
export function useOfferedEnvironments(
  options: readonly EnvironmentOption[],
  current: EnvironmentId,
): readonly EnvironmentOption[] {
  const copies = useCopies(options, current);
  if (copies.every(({ owner }) => owner.kind === "you")) return options;
  const kept = new Map(offered(copies, current).map((copy) => [copy.environment, copy]));
  return options.flatMap((option) => {
    const copy = kept.get(option.environmentId);
    if (!copy) return [];
    return [copy.owner.kind === "you" ? option : { ...option, lent: true }];
  });
}

const NO_OPTIONS: readonly EnvironmentOption[] = [];

/** Whether you may only watch the threads there. */
export const useOnlyWatches = (environmentId: EnvironmentId) =>
  useCopies(NO_OPTIONS, environmentId).some(onlyWatches);

export type AiSources = Sources & {
  choose: (environment: EnvironmentId) => void;
  /** A choice is being carried out. */
  moving: boolean;
  /** Why this draft must stay where it is. */
  locked: string | null;
  clone: (() => void) | null;
  /** Opens a new thread with your own AI, in your own copy. */
  startOwn: (() => void) | null;
};

/** Set around a composer when someone else's AI is involved. Model pickers show it. */
export const AiSourcesContext = createContext<AiSources | null>(null);

export function useAiSources(input: {
  environmentId: EnvironmentId;
  composer: ComposerThreadTarget;
  draftId: DraftId | null;
  draft: DraftSessionState | null;
  started: boolean;
  locked: string | null;
  project: EnvironmentProject | null;
  options: readonly EnvironmentOption[];
  chosenAgent: string | null;
  moving: boolean;
  choose: (environment: EnvironmentId) => void;
}): AiSources | null {
  const { environmentId, draftId, draft, project, options, chosenAgent } = input;
  const { links } = useLinks();
  const copies = useCopies(options, environmentId);
  const targets = useAddProjectTargets(project, options);
  const newThread = useNewThreadHandler();
  const here = copies.find((copy) => copy.environment === environmentId);
  const owner = here?.owner;

  const sources = sourcesFor({
    you: links?.person.name ?? "You",
    copies,
    current: environmentId,
    movable: draftId !== null && !draft?.promotedTo && !input.started,
    cloneTargets: targets
      .map((target) => target.environmentId)
      .filter((id) => readOwner(id).kind === "you"),
    hasAddress: Boolean(project?.repositoryIdentity?.locator.remoteUrl),
  });

  const place = useRef<{ draftId: DraftId; environmentId: EnvironmentId; place: Place } | null>(
    null,
  );
  useEffect(() => {
    if (draftId === null || draft === null || owner === undefined) {
      place.current = null;
      return;
    }
    const content = useComposerDraftStore.getState().getComposerDraft(draftId);
    const now: Place = {
      owner,
      worktree: draft.worktreePath,
      base: draft.envMode === "worktree" && draft.worktreePath === null ? draft.branch : null,
      pullRequest: draft.checkoutPullRequest != null,
      attachments: (content?.images.length ?? 0) + (content?.files.length ?? 0),
    };
    const before = place.current;
    // An unlinked device loses its owner before the draft leaves it.
    if (
      owner.kind === "unknown" &&
      before?.draftId === draftId &&
      before.environmentId === environmentId
    ) {
      return;
    }
    place.current = { draftId, environmentId, place: now };
    if (before?.draftId !== draftId || before.environmentId === environmentId) return;
    const note = movedNote(before.place, now, readOwner(before.environmentId).kind === "unknown");
    if (note) toastManager.add(stackedThreadToast({ type: "info", ...note }));
  }, [draftId, draft, environmentId, owner]);

  const choice = useRef<{ environmentId: EnvironmentId; agents: readonly Agent[]; chosen: string | null } | null>(null);
  const agents = here?.agents;
  useEffect(() => {
    if (owner?.kind !== "other" || !agents) {
      choice.current = null;
      return;
    }
    const before = choice.current;
    choice.current = { environmentId, agents, chosen: chosenAgent };
    if (before?.environmentId !== environmentId) return;
    const note = takenBack(owner.name, before, choice.current);
    if (note) toastManager.add(stackedThreadToast({ type: "warning", ...note }));
  }, [environmentId, owner, agents, chosenAgent]);

  if (!sources) return null;
  const ownProject = options.find((option) => option.environmentId === sources.own)?.projectId;
  const { cloneTo } = sources.missing ?? { cloneTo: null };
  return {
    ...sources,
    choose: input.choose,
    moving: input.moving,
    locked: input.locked,
    clone:
      project && cloneTo
        ? () =>
            openAddProjectToMachine({
              projectRef: scopeProjectRef(project.environmentId, project.id),
              targetEnvironmentId: cloneTo,
            })
        : null,
    startOwn:
      sources.own && ownProject
        ? () => {
            const content = useComposerDraftStore.getState().getComposerDraft(input.composer);
            const prompt = composerDraftHasNonPromptContent(content) ? "" : content?.prompt;
            void newThread(
              scopeProjectRef(sources.own!, ownProject),
              prompt ? { prompt } : undefined,
            );
          }
        : null,
  };
}
