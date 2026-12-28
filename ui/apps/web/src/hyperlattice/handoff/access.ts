import { isPickableProjectMember } from "@t3tools/client-runtime/state/project-grouping";
import type {
  EnvironmentProject,
  EnvironmentThreadShell,
} from "@t3tools/client-runtime/state/shell";

import { readProjects } from "../../state/entities";
import { readEnvironment, readPrimaryEnvironmentId } from "../../state/environments";
import { repositoryOf } from "../activity/others";
import { readOwner } from "../ai/owners";
import type { LinkedDevice, Links } from "../links";
import { sees } from "../people/seen";

/** Anyone can claim to be you. Only a device that you gave everything is yours. */
const isYours = (links: Links, { person, gives }: LinkedDevice) =>
  gives === "owner" && person.id === links.person.id;

/** Devices of other people: of one of them, or of all. */
export const othersDevices = (links: Links | null, person?: string): LinkedDevice[] =>
  links?.devices.filter(
    (link) => !isYours(links, link) && (person === undefined || link.person.id === person),
  ) ?? [];

/** Whether someone else may open a thread of this computer. */
export function maySee(links: Links | null, person: string, thread: EnvironmentThreadShell) {
  const devices = othersDevices(links, person);
  const guests = devices.filter(({ gives }) => gives === "guest");
  return devices.some(({ gives }) => gives === "owner") || sees(guests, thread);
}

/** Their devices that can be shown one more thread of a project: those that see the project. */
export const mayBeShown = (links: Links | null, person: string, project: string) =>
  othersDevices(links, person).filter(
    ({ gives, shares }) => gives === "guest" && Object.hasOwn(shares, project),
  );

/** Your projects on devices that are on, with those of this computer first. */
export function ownProjects(): EnvironmentProject[] {
  const here = readPrimaryEnvironmentId();
  const isHere = ({ environmentId }: EnvironmentProject) => Number(environmentId === here);
  return readProjects()
    .filter(
      (project) =>
        isPickableProjectMember(project) &&
        readOwner(project.environmentId).kind === "you" &&
        readEnvironment(project.environmentId)?.connection.phase === "connected",
    )
    .toSorted((a, b) => isHere(b) - isHere(a) || a.title.localeCompare(b.title));
}

export const ownCopyOf = (repository: string | null) =>
  repository === null
    ? undefined
    : ownProjects().find((project) => repositoryOf(project) === repository);
