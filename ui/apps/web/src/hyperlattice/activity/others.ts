import type {
  EnvironmentProject,
  EnvironmentThreadShell,
} from "@t3tools/client-runtime/state/shell";
import { resolveProviderInstanceDisplayName } from "@t3tools/client-runtime/state/provider-instance-display";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import {
  ACTIVITY_DONE_MS,
  ACTIVITY_MAX_FILES,
  ACTIVITY_MAX_THREADS,
  activityLine,
  type ActivityReport,
  type ActivityState,
  type EnvironmentId,
  isListedThreadLineage,
  ProviderDriverKind,
  repositoryGroupingKeyOf,
  type ServerProvider,
  type ThreadId,
} from "@t3tools/contracts";

import type { Person } from "../people-state";

/** A question that nobody answered for a day says little about what happens now. */
export const WAITING_MS = 24 * 60 * 60_000;

/** Work of someone else, in a repository that this computer also has. */
export type OthersThread = {
  key: string;
  environment: EnvironmentId;
  thread: ThreadId;
  repository: string;
  person: string;
  personKey?: string;
  device: string;
  title: string;
  agent: string;
  model: string;
  state: ActivityState;
  branch: string | null;
  /** The checkout it works in, on its own device. */
  folder: string;
  run: string | null;
  updatedAt: number;
};

/** `files` from the repository's root, newest first. */
export type Changes = { files: readonly string[]; more: number };

const ORDER: Record<ActivityState, number> = { working: 0, waiting: 1, done: 2 };

export const repositoryOf = (project: Pick<EnvironmentProject, "repositoryIdentity"> | null) =>
  project?.repositoryIdentity ? repositoryGroupingKeyOf(project.repositoryIdentity) : null;

/** Whether lists of threads show it: subagents and what was put away are left out. */
export const isListed = (thread: EnvironmentThreadShell) =>
  thread.archivedAt === null && thread.deletedAt === null && isListedThreadLineage(thread.lineage);

export const endedAt = (thread: EnvironmentThreadShell) =>
  Date.parse(thread.latestRun?.completedAt ?? thread.updatedAt);

/** Their device lists only the agents that it lends you, which may not include this one. */
export function agentOf(
  { environmentId, modelSelection: { instanceId } }: EnvironmentThreadShell,
  providers: ReadonlyMap<EnvironmentId, readonly ServerProvider[]>,
): string {
  const provider = providers.get(environmentId)?.find((entry) => entry.instanceId === instanceId);
  return resolveProviderInstanceDisplayName(
    // An agent's ID is its driver's name, unless its owner added a second one.
    provider ?? { instanceId, driver: ProviderDriverKind.make(instanceId) },
  );
}

/** Who has each device that is on. */
export const ownersOf = (people: readonly Person[]) =>
  new Map(
    people.flatMap((person) =>
      person.devices.flatMap(({ online, environment, name }) =>
        online && environment !== null ? [[environment, { person, device: name }] as const] : [],
      ),
    ),
  );

function stateOf(thread: EnvironmentThreadShell, now: number) {
  const updated = Date.parse(thread.updatedAt);
  if (
    thread.hasPendingApprovals ||
    thread.hasPendingUserInput ||
    thread.pendingSubagentRequest != null
  ) {
    return now - updated < WAITING_MS ? { state: "waiting" as const, at: updated } : null;
  }
  if (isThreadWorking(thread)) return { state: "working" as const, at: updated };
  if (thread.latestRun === null) return null;
  const at = endedAt(thread);
  return now - at < ACTIVITY_DONE_MS ? { state: "done" as const, at } : null;
}

export function othersThreads(world: {
  people: readonly Person[];
  projects: readonly EnvironmentProject[];
  threads: readonly EnvironmentThreadShell[];
  providers: ReadonlyMap<EnvironmentId, readonly ServerProvider[]>;
  primary: EnvironmentId | null;
  now: number;
}): OthersThread[] {
  const owners = ownersOf(world.people.filter(({ you }) => !you));
  if (owners.size === 0) return [];
  const here = new Set<string>();
  const shared = new Map<string, { repository: string; folder: string }>();
  for (const project of world.projects) {
    const yours = project.environmentId === world.primary;
    if (!yours && !owners.has(project.environmentId)) continue;
    const repository = repositoryOf(project);
    if (repository === null) continue;
    if (yours) here.add(repository);
    shared.set(`${project.environmentId}/${project.id}`, {
      repository,
      folder: project.workspaceRoot,
    });
  }
  const found: OthersThread[] = [];
  // It runs each time any thread starts or stops, and most threads are your own or put away.
  for (const thread of world.threads) {
    const owner = owners.get(thread.environmentId);
    if (!owner || !isListed(thread)) continue;
    const project = shared.get(`${thread.environmentId}/${thread.projectId}`);
    if (!project || !here.has(project.repository)) continue;
    const activity = stateOf(thread, world.now);
    if (activity === null) continue;
    found.push({
      key: `${thread.environmentId}/${thread.id}`,
      environment: thread.environmentId,
      thread: thread.id,
      repository: project.repository,
      folder: thread.worktreePath ?? project.folder,
      person: owner.person.name,
      personKey: owner.person.key,
      device: owner.device,
      title: thread.title,
      agent: agentOf(thread, world.providers),
      model: thread.modelSelection.model,
      state: activity.state,
      branch: thread.branch,
      run: thread.latestRun?.runId ?? null,
      updatedAt: activity.at,
    });
  }
  return found
    .sort((a, b) => ORDER[a.state] - ORDER[b.state] || b.updatedAt - a.updatedAt)
    .slice(0, ACTIVITY_MAX_THREADS);
}

/** What the server is told: cut to its limits, which refuse a report that is over them. */
export function reportOf(
  threads: readonly OthersThread[],
  changes: ReadonlyMap<string, Changes>,
): ActivityReport {
  return {
    threads: threads.map((thread) => {
      const changed = changes.get(thread.key);
      return {
        // A key must match exactly, so one that is cut only fails to match.
        repository: activityLine(thread.repository, "repository"),
        person: activityLine(thread.person, "person"),
        device: activityLine(thread.device, "device"),
        title: activityLine(thread.title, "title"),
        agent: activityLine(thread.agent, "agent"),
        model: activityLine(thread.model, "model"),
        state: thread.state,
        branch: thread.branch === null ? null : activityLine(thread.branch, "branch"),
        files:
          changed?.files.slice(0, ACTIVITY_MAX_FILES).map((file) => activityLine(file, "file")) ??
          null,
        moreFiles: changed
          ? changed.more + Math.max(0, changed.files.length - ACTIVITY_MAX_FILES)
          : 0,
        updatedAt: thread.updatedAt,
      };
    }),
  };
}
