import type {
  EnvironmentProject,
  EnvironmentThreadShell,
} from "@t3tools/client-runtime/state/shell";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import { effectiveSnoozed } from "@t3tools/client-runtime/state/thread-settled";
import { resolveThreadRequest } from "@t3tools/client-runtime/state/thread-status";
import { type EnvironmentId, filesInCommonWith, type ServerProvider } from "@t3tools/contracts";
import * as DateTime from "effect/DateTime";

import {
  agentOf,
  type Changes,
  endedAt,
  isListed,
  type OthersThread,
  ownersOf,
  repositoryOf,
  WAITING_MS,
} from "../activity/others";
import type { Person } from "../people-state";

export const FINISHED_MS = 24 * 60 * 60_000;

export type TeamThread = Omit<OthersThread, "repository"> & {
  /** `null` if its project has none that two people could share. */
  repository: string | null;
  owner: Person;
  project: string;
  status: string;
};
export type Groups = Record<"needs" | "working" | "finished", TeamThread[]>;

const ASKS = {
  approval: "Needs approval",
  input: "Has a question",
  action: "Needs you to act",
  request: "Has a guest's message",
};

// A revoked device can still have cached threads until its connection is removed.
function teamOwners(people: readonly Person[]) {
  const owners = ownersOf(people);
  for (const { devices } of people) {
    for (const { link, environment } of devices) {
      if (link?.gets === "none" && environment !== null) owners.delete(environment);
    }
  }
  return owners;
}

/** A thread that you put off stays off until it asks again. */
const asksYou = (thread: EnvironmentThreadShell, now: number) =>
  resolveThreadRequest(thread) !== null &&
  isListed(thread) &&
  !effectiveSnoozed(thread, { now: new Date(now).toISOString() });

/** How many threads on your own devices wait for you. */
export function countNeedingYou(
  people: readonly Person[],
  threads: readonly EnvironmentThreadShell[],
  now: number,
) {
  const yours = teamOwners(people.filter(({ you }) => you));
  let count = 0;
  for (const thread of threads) {
    if (yours.has(thread.environmentId) && asksYou(thread, now)) count++;
  }
  return count;
}

function askedAt(thread: EnvironmentThreadShell) {
  const request = thread.source?.pendingRuntimeRequest;
  return request
    ? DateTime.toEpochMillis(request.createdAt)
    : Date.parse(thread.pendingUserInputAt ?? thread.updatedAt);
}

/** What a thread does, and since when. `null` if it is not worth a look now. */
function activityOf(thread: EnvironmentThreadShell, owner: Person, now: number) {
  const request = resolveThreadRequest(thread);
  if (request !== null) {
    const at = askedAt(thread);
    if (owner.you) {
      return asksYou(thread, now) ? { state: "waiting" as const, status: ASKS[request], at } : null;
    }
    return now - at < WAITING_MS ? { state: "waiting" as const, status: "Waiting for", at } : null;
  }
  const run = thread.latestRun;
  if (isThreadWorking(thread)) {
    const started = thread.runtime?.activityStartedAt ?? run?.startedAt ?? run?.requestedAt;
    return {
      state: "working" as const,
      status: "Working",
      at: Date.parse(started ?? thread.updatedAt),
    };
  }
  if (run === null) return null;
  const at = endedAt(thread);
  if (now - at >= FINISHED_MS) return null;
  const status =
    run.status === "failed"
      ? "Failed"
      : run.status === "interrupted" || run.status === "cancelled"
        ? "Stopped"
        : "Finished";
  return { state: "done" as const, status, at };
}

/** Everyone's threads on devices that are on, by what they ask of you. */
export function teamThreads(world: {
  people: readonly Person[];
  projects: readonly EnvironmentProject[];
  threads: readonly EnvironmentThreadShell[];
  providers: ReadonlyMap<EnvironmentId, readonly ServerProvider[]>;
  now: number;
}): Groups {
  const owners = teamOwners(world.people);
  const projects = new Map(
    world.projects.map((project) => [`${project.environmentId}/${project.id}`, project]),
  );
  const groups: Groups = { needs: [], working: [], finished: [] };
  for (const thread of world.threads) {
    const found = owners.get(thread.environmentId);
    if (!found || !isListed(thread)) continue;
    const owner = found.person;
    const activity = activityOf(thread, owner, world.now);
    if (activity === null) continue;
    const project = projects.get(`${thread.environmentId}/${thread.projectId}`);
    const { state, status, at } = activity;
    const group =
      state === "done" ? "finished" : state === "waiting" && owner.you ? "needs" : "working";
    groups[group].push({
      key: `${thread.environmentId}/${thread.id}`,
      environment: thread.environmentId,
      thread: thread.id,
      repository: repositoryOf(project ?? null),
      owner,
      person: owner.name,
      device: found.device,
      title: thread.title.trim() || "Untitled thread",
      agent: agentOf(thread, world.providers),
      model: thread.modelSelection.model,
      project: project && !project.isScratch ? project.title : "",
      state,
      status,
      branch: thread.branch,
      folder: thread.worktreePath ?? project?.workspaceRoot ?? "",
      run: thread.latestRun?.runId ?? null,
      updatedAt: at,
    });
  }
  const latest = (a: TeamThread, b: TeamThread) => b.updatedAt - a.updatedAt;
  // Who waited longest for you comes first. What still runs comes before what waits for others.
  groups.needs.sort((a, b) => a.updatedAt - b.updatedAt);
  groups.working.sort(
    (a, b) => Number(a.state === "waiting") - Number(b.state === "waiting") || latest(a, b),
  );
  groups.finished.sort(latest);
  return groups;
}

/** Those of one person, or of everyone, that have every word somewhere. */
export function matching(
  threads: readonly TeamThread[],
  person: string | null,
  query: string,
): TeamThread[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  return threads.filter((thread) => {
    if (person !== null && thread.owner.key !== person) return false;
    if (words.length === 0) return true;
    const { title, agent, project, branch, device, owner } = thread;
    const text = [title, agent, project, branch, device, owner.name, owner.you ? "you" : ""]
      .join("\n")
      .toLowerCase();
    return words.every((word) => text.includes(word));
  });
}

/** `people` are the others, with "You" first. */
export type Overlap = { files: readonly string[]; people: readonly string[] };

/** What one person changed in a repository, by thread. */
type Side = { owner: Person; rows: { key: string; files: readonly string[] }[] };

/** Unfinished threads of different people that changed the same files of a repository. */
export function overlapsIn(
  threads: readonly TeamThread[],
  changes: ReadonlyMap<string, Changes>,
): ReadonlyMap<string, Overlap> {
  const repositories = new Map<string, Map<string, Side>>();
  for (const { key, owner, repository, state } of threads) {
    const files = changes.get(key)?.files ?? [];
    if (state === "done" || repository === null || files.length === 0) continue;
    const sides = repositories.get(repository) ?? new Map<string, Side>();
    repositories.set(repository, sides);
    const side: Side = sides.get(owner.key) ?? { owner, rows: [] };
    sides.set(owner.key, side);
    side.rows.push({ key, files });
  }
  const found = new Map<string, Overlap>();
  for (const sides of repositories.values()) {
    if (sides.size < 2) continue;
    // Someone's threads count as one here, so that many of them are not compared one by one.
    const all = [...sides.values()].map((side) => ({
      ...side,
      shared: filesInCommonWith(side.rows.flatMap(({ files }) => files)),
    }));
    for (const { owner, rows } of all) {
      for (const { key, files } of rows) {
        const same = new Set<string>();
        const people: string[] = [];
        for (const other of all) {
          if (other.owner.key === owner.key) continue;
          const common = other.shared(files);
          if (common.length === 0) continue;
          for (const file of common) same.add(file);
          if (other.owner.you) people.unshift("You");
          else people.push(other.owner.name);
        }
        if (people.length === 0) continue;
        // The newest change stays first, whoever else made it.
        found.set(key, { files: files.filter((file) => same.has(file)), people });
      }
    }
  }
  return found;
}
