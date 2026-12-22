import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import {
  deriveLogicalProjectKeyFromSettings,
  isPickableProjectMember,
  selectProjectGroupingSettings,
} from "@t3tools/client-runtime/state/project-grouping";
import type { EnvironmentId, ScopedProjectRef } from "@t3tools/contracts";

import { getClientSettings } from "../../hooks/useSettings";
import { readProject, readProjects } from "../../state/entities";
import {
  type EnvironmentPresentation,
  readEnvironment,
  readPrimaryEnvironmentId,
} from "../../state/environments";
import { type Links, readLinks } from "../links";
import { isLinked, servedBy } from "../people-state";
import { type Owner, ownerOf } from "./sources";

export const ownerIn = (links: Links | null, environment: EnvironmentPresentation) =>
  ownerOf(
    links,
    isLinked(environment),
    links?.devices.find((link) => servedBy(link)(environment)),
  );

/** For handlers. An environment that is gone is nobody's. */
export function readOwner(id: EnvironmentId): Owner {
  const environment = readEnvironment(id);
  return environment ? ownerIn(readLinks(), environment) : { kind: "unknown" };
}

/**
 * Where a new thread starts. If nobody named a machine, someone else's would draw on their AI
 * unasked, so your own copy of the repository goes first. A branch, a worktree and a group
 * belong to one machine, so they name it too.
 */
export function newThreadPlace(
  ref: ScopedProjectRef,
  options?: {
    exactProject?: boolean;
    branch?: string | null;
    worktreePath?: string | null;
    group?: unknown;
  },
): ScopedProjectRef {
  const named =
    options?.exactProject || options?.branch || options?.worktreePath || options?.group;
  return named ? ref : ownCopyOf(ref);
}

function ownCopyOf(ref: ScopedProjectRef): ScopedProjectRef {
  if (readOwner(ref.environmentId).kind !== "other") return ref;
  const own = ownProjectLike(ref);
  return own ? scopeProjectRef(own.environmentId, own.id) : ref;
}

/** Your own copy of the same repository, on a device that is on. */
export function ownProjectLike(ref: ScopedProjectRef) {
  const project = readProject(ref);
  if (!project) return null;
  const settings = selectProjectGroupingSettings(getClientSettings());
  const key = deriveLogicalProjectKeyFromSettings(project, settings);
  const yours = readProjects().filter(
    (candidate) =>
      isPickableProjectMember(candidate) &&
      deriveLogicalProjectKeyFromSettings(candidate, settings) === key &&
      readOwner(candidate.environmentId).kind === "you",
  );
  const online = yours.filter(
    ({ environmentId }) => readEnvironment(environmentId)?.connection.phase === "connected",
  );
  const here = readPrimaryEnvironmentId();
  return online.find(({ environmentId }) => environmentId === here) ?? online[0] ?? null;
}
