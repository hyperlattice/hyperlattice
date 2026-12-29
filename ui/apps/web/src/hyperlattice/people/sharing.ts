import { resolveProviderInstanceDisplayName } from "@t3tools/client-runtime/state/provider-instance-display";
import type { EnvironmentId, ServerProvider } from "@t3tools/contracts";

import type { LinkedDevice } from "../links";
import type { Person } from "../people-state";

/** Agents that can be kept inside a shared project. The server refuses others: `forGuests` in guest.ts. */
const FOR_GUESTS = new Set<string>(["claudeAgent", "codex"]);

/** One of your agents on this computer, as something that others may or may not use. */
export type OwnAgent = {
  id: string;
  name: string;
  /** The plan and account it draws on. */
  account: string | null;
  provider: ServerProvider;
  /** Why others can't use it. */
  refusal: string | null;
};

export function ownAgents(providers: readonly ServerProvider[]): OwnAgent[] {
  return providers
    .filter(({ enabled, installed }) => enabled && installed)
    .map((provider) => ({
      id: provider.instanceId,
      name: resolveProviderInstanceDisplayName(provider),
      account: [provider.auth.label, provider.auth.email].filter(Boolean).join(" · ") || null,
      provider,
      refusal: !FOR_GUESTS.has(provider.driver)
        ? "Only you: it can't be kept inside a shared project"
        : provider.auth.status === "unauthenticated"
          ? "Not signed in on this computer"
          : null,
    }))
    .toSorted((a, b) => Number(a.refusal !== null) - Number(b.refusal !== null));
}

/** What to call someone in a sentence or under a tile. */
export const shortName = (name: string) => name.trim().split(/\s+/)[0] || "?";

/** Those of their devices that may open this one as a guest. */
export const guestLinks = (person: Person): LinkedDevice[] =>
  person.devices.flatMap(({ link }) => (link?.gives === "guest" ? [link] : []));

/** An agent counts as shared if any of their devices may run it, so nothing stays hidden. */
export const sharedWith = (person: Person): string[] => [
  ...new Set(guestLinks(person).flatMap(({ ai }) => ai)),
];

/** What one side may run on the other's devices. */
export type Reach =
  /** Can't open their devices at all. */
  | { kind: "none" }
  | { kind: "unknown" }
  | { kind: "watch" }
  | { kind: "agents"; names: string[] }
  | { kind: "everything" };

const reachOf = (names: string[]): Reach =>
  names.length === 0 ? { kind: "watch" } : { kind: "agents", names: [...new Set(names)] };

export function youCanUse(person: Person): Reach {
  const open = person.devices.filter(({ link }) => link === null || link.gets !== "none");
  if (open.length === 0) return { kind: "none" };
  if (open.some(({ link }) => link === null || link.gets === "owner")) {
    return { kind: "everything" };
  }
  const known = open.flatMap(({ agents }) => (agents === null ? [] : [agents]));
  if (known.length === 0) return { kind: "unknown" };
  return reachOf(known.flat().map(resolveProviderInstanceDisplayName));
}

/** `mine` is `null` while this computer's agents are not known. */
export function theyCanUse(person: Person, mine: readonly OwnAgent[] | null): Reach {
  const gives = person.devices.flatMap(({ link }) => (link ? [link.gives] : []));
  if (gives.includes("owner")) return { kind: "everything" };
  if (!gives.includes("guest")) return { kind: "none" };
  const ids = sharedWith(person);
  if (ids.length > 0 && mine === null) return { kind: "unknown" };
  // An agent that was turned off since stays in the list, but can't run.
  return reachOf(
    (mine ?? []).flatMap(({ id, name, refusal }) =>
      ids.includes(id) && refusal === null ? [name] : [],
    ),
  );
}

const LIST = new Intl.ListFormat("en", { type: "unit" });
const SENTENCE = new Intl.ListFormat("en", { type: "conjunction" });
export const sayList = (names: readonly string[]) => SENTENCE.format(names);

/** What a link lets someone see and use, by the names of the projects and agents. */
export function sayInvite(
  projects: readonly string[],
  past: boolean,
  agents: readonly string[],
): string[] {
  const alone = projects.length === 0;
  if (alone && agents.length === 0) {
    return ["They can message you. They see none of your threads and can't use your AI."];
  }
  return [
    alone
      ? "They see none of your threads yet."
      : `They see ${past ? "all" : "new"} threads in ${sayList(projects)}.`,
    agents.length === 0
      ? "They can use nothing, they only watch."
      : // Agents run for others only inside a shared project.
        `They can use ${sayList(agents)} on your account${alone ? ", once you share a project" : ""}.`,
  ];
}

/** Names are what people call themselves, so two may claim the same one. */
export const sharesName = (person: Person, people: readonly Person[]) =>
  people.some(
    (other) =>
      other.key !== person.key &&
      other.name.trim().toLowerCase() === person.name.trim().toLowerCase(),
  );

export function sayReach(reach: Reach, side: "you" | "they"): string {
  switch (reach.kind) {
    case "none":
      return side === "you" ? "nothing, you can't open their devices" : "nothing on this computer";
    case "unknown":
      return "not known right now";
    case "watch":
      return `nothing, ${side === "you" ? "you" : "they"} only watch`;
    case "agents":
      return LIST.format(reach.names);
    case "everything":
      return "everything";
    default: {
      const _exhaustive: never = reach;
      return _exhaustive;
    }
  }
}

const environmentsOf = (person: Person) =>
  person.devices.flatMap(({ environment }) => (environment === null ? [] : [environment]));

/** What the thread list leaves out to show one person. `null` if that would change nothing. */
export function othersThan(
  person: Person,
  people: readonly Person[],
): ReadonlySet<EnvironmentId> | null {
  const theirs = new Set(environmentsOf(person));
  const others = people.flatMap(environmentsOf).filter((id) => !theirs.has(id));
  return theirs.size === 0 || others.length === 0 ? null : new Set(others);
}

/** Whose threads the list is down to, if that is one person. */
export const onlyShown = (people: readonly Person[], excluded: ReadonlySet<EnvironmentId>) =>
  people.find((person) => {
    const others = othersThan(person, people);
    return (
      others !== null &&
      environmentsOf(person).every((id) => !excluded.has(id)) &&
      [...others].every((id) => excluded.has(id))
    );
  });
