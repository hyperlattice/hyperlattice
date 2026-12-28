import type { EnvironmentId } from "@t3tools/contracts";

import type { Links, LinkedDevice } from "../links";

/** Whose device an environment is, and so whose AI a thread there draws on. */
export type Owner =
  | { kind: "you" }
  /** A linked device whose link is not known yet, or no longer exists. */
  | { kind: "unknown" }
  | {
      kind: "other";
      id: string;
      name: string;
      /** A guest runs only what the owner chose. */
      guest: boolean;
    };

export function ownerOf(
  links: Links | null,
  linked: boolean,
  link: LinkedDevice | undefined,
): Owner {
  if (!linked) return { kind: "you" };
  if (!links || !link || link.gets === "none") return { kind: "unknown" };
  // Anyone can claim to be you. Only a device that you gave everything is yours.
  if (link.gives === "owner" && link.person.id === links.person.id) return { kind: "you" };
  return {
    kind: "other",
    id: link.person.id,
    name: link.person.name,
    guest: link.gets === "guest",
  };
}

/** One environment's copy of the project. */
export type Copy = {
  environment: EnvironmentId;
  /** What its device is called. */
  device: string;
  owner: Owner;
  /** The computer you are at. */
  here: boolean;
  online: boolean;
  /** The agents you may run there. `null` while that is not known. */
  agents: readonly Agent[] | null;
};
export type Agent = { id: string; name: string };

/** One person's AI, as a choice for a new thread. */
export type Source = {
  key: string;
  /** Whose letter to show. */
  name: string;
  /** Always says whose usage it is. */
  label: string;
  detail: string;
  /** Where the thread would run. `null` if it can't be chosen. */
  environment: EnvironmentId | null;
  selected: boolean;
};

/** What is missing before your own AI can work on this project. */
export type Missing = {
  reason: string;
  /** Your device that can clone the repository. */
  cloneTo: EnvironmentId | null;
};

export type Sources = {
  /** Whose usage the current choice draws on, if not yours. `null` name: not known. */
  lender: { id?: string; name: string | null; guest: boolean } | null;
  /** The owner of this device chose no agent that you may run. */
  watching: boolean;
  /** Empty if there is nothing to choose, such as in a thread that has started. */
  choices: readonly Source[];
  /** The copy that your own AI works in. */
  own: EnvironmentId | null;
  /** Set when there is no such copy. */
  missing: Missing | null;
};

export const usageOf = (name: string) => `${name}'s usage`;

const runnable = (copy: Copy) =>
  copy.online && (copy.owner.kind === "you" || (copy.agents?.length ?? 0) > 0);

/** The owner chose no agent that you may run there. */
export const onlyWatches = ({ owner, agents }: Copy) =>
  owner.kind === "other" && owner.guest && agents?.length === 0;

const best = (copies: readonly Copy[], current: EnvironmentId) =>
  copies.find(({ environment }) => environment === current) ??
  copies.find((copy) => copy.here) ??
  copies[0];

/**
 * Leaves out the copies on other people's devices where you may run nothing.
 * The current one stays, because the thread is there.
 */
export const offered = (copies: readonly Copy[], current: EnvironmentId | null) =>
  copies.filter(
    (copy) =>
      copy.owner.kind === "you" ||
      copy.environment === current ||
      (copy.agents?.length ?? 0) > 0,
  );

/** `null` means that the picker needs nothing extra: only your own AI is involved. */
export function sourcesFor(input: {
  you: string;
  copies: readonly Copy[];
  current: EnvironmentId;
  /** Only an unsent draft can still move. */
  movable: boolean;
  /** Your devices without a copy that can clone the repository. */
  cloneTargets: readonly EnvironmentId[];
  hasAddress: boolean;
}): Sources | null {
  const { copies, current, movable } = input;
  const here = copies.find(({ environment }) => environment === current);
  if (!here) return null;
  const { owner } = here;
  const lender =
    owner.kind === "you"
      ? null
      : owner.kind === "unknown"
        ? { name: null, guest: true }
        : { id: owner.id, name: owner.name, guest: owner.guest };
  const watching = onlyWatches(here);

  const others = new Map<string, { name: string; copies: Copy[] }>();
  for (const copy of copies) {
    if (copy.owner.kind !== "other") continue;
    if (!runnable(copy) && (copy !== here || watching)) continue;
    const group = others.get(copy.owner.id);
    if (group) group.copies.push(copy);
    else others.set(copy.owner.id, { name: copy.owner.name, copies: [copy] });
  }
  if (lender === null && (!movable || others.size === 0)) return null;

  const yours = copies.filter((copy) => copy.owner.kind === "you");
  const ready = best(yours.filter(runnable), current) ?? (owner.kind === "you" ? here : undefined);
  const missing = ready
    ? null
    : yours[0]
      ? { reason: `Your copy is on ${yours[0].device}, which is offline.`, cloneTo: null }
      : {
          reason: !input.hasAddress
            ? "You have no copy of this project, and it has no repository address to clone."
            : input.cloneTargets.length > 0
              ? "You have no copy of this project on your device yet."
              : "You have no copy of this project, and your device can't clone it right now.",
          cloneTo: input.hasAddress ? (input.cloneTargets[0] ?? null) : null,
        };
  const own = ready?.environment ?? null;
  if (!movable) return { lender, watching, choices: [], own, missing };

  const choices: Source[] = [
    {
      key: "you",
      name: input.you,
      label: "Your usage",
      detail: ready ? `Runs on ${ready.here ? "this device" : ready.device}` : yours[0] ? "Offline" : "No copy here",
      environment: own,
      selected: owner.kind === "you",
    },
    ...[...others].map(([key, group]) => {
      const copy = best(group.copies, current)!;
      return {
        key,
        name: group.name,
        label: usageOf(group.name),
        detail: copy.online ? `Runs on ${copy.device}` : `${copy.device} is offline`,
        environment: copy.environment,
        selected: copy === here,
      };
    }),
  ];
  return { lender, watching, choices, own, missing };
}

/** Why nothing may be sent now. The screen must say whose AI answers before anyone's does. */
export function blockedBy(sources: Sources | null): string | null {
  if (!sources?.lender) return null;
  if (sources.lender.name === null) return "Not sure whose device this is. It may be unlinked.";
  return sources.watching ? noneShared(sources.lender.name) : null;
}

export const noneShared = (name: string) => `${name} hasn't shared any AI with you.`;

type Choice = { agents: readonly Agent[]; chosen: string | null };

/** What to say when the owner takes back the agent that was chosen here. */
export function takenBack(
  name: string,
  before: Choice,
  now: Choice,
): { title: string; description: string } | null {
  const lost = before.agents.find(({ id }) => id === before.chosen);
  if (!lost || now.agents.some(({ id }) => id === lost.id)) return null;
  const next = now.agents.find(({ id }) => id === now.chosen);
  return {
    title: `${name} no longer shares ${lost.name} with you`,
    description: next
      ? `This thread now uses ${name}'s ${next.name}, unless you choose something else.`
      : `Nothing more is sent to ${name}'s device. You can go on with your own AI.`,
  };
}

export type Place = {
  owner: Owner;
  worktree: string | null;
  /** What a new worktree would start from. */
  base: string | null;
  pullRequest: boolean;
  attachments: number;
};

/** What a draft could not take along to another person's device, or back, and what went there. */
export function movedNote(
  from: Place,
  to: Place,
  /** The device it was on was unlinked, so nobody chose this move. */
  unlinked = false,
): { title: string; description: string } | null {
  const toOther = to.owner.kind === "other" ? to.owner.name : null;
  if (toOther === null && from.owner.kind !== "other") return null;
  const notes: string[] = [];
  if (from.worktree !== null && to.worktree === null) {
    notes.push("The worktree you picked stays behind. Check where the thread starts.");
  } else if (from.pullRequest && !to.pullRequest) {
    notes.push("The pull request checkout stays behind.");
  } else if (from.base !== null && to.base !== null && to.base !== from.base) {
    notes.push(`This copy has no branch ${from.base}, so the thread starts from ${to.base}.`);
  }
  if (toOther !== null && to.attachments > 0) {
    notes.push(
      `${to.attachments === 1 ? "Your attachment is" : `Your ${to.attachments} attachments are`} copied to ${toOther}'s device.`,
    );
  }
  if (unlinked && from.owner.kind === "other") {
    return {
      title: `${from.owner.name}'s device is no longer linked`,
      description: [
        toOther === null
          ? "This thread now uses your own AI."
          : `This thread now uses ${toOther}'s AI.`,
        ...notes,
      ].join(" "),
    };
  }
  if (notes.length === 0) return null;
  return {
    title: toOther === null ? "Back to your own AI" : `This thread now uses ${toOther}'s AI`,
    description: notes.join(" "),
  };
}
