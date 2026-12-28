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
const WAITING_MS = 24 * 60 * 60_000;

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
  const at = Date.parse(thread.latestRun.completedAt ?? thread.updatedAt);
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
  const here = new Set<string>();
  const shared = new Map<string, { repository: string; folder: string }>();
  for (const project of world.projects) {
    const repository = repositoryOf(project);
    if (repository === null) continue;
    if (project.environmentId === world.primary) here.add(repository);
    shared.set(`${project.environmentId}/${project.id}`, {
      repository,
      folder: project.workspaceRoot,
    });
  }
  const owners = new Map<EnvironmentId, { person: string; personKey: string; device: string }>();
  for (const person of world.people) {
    if (person.you) continue;
    for (const { online, environment, name } of person.devices) {
      if (online && environment !== null)
        owners.set(environment, { person: person.name, personKey: person.key, device: name });
    }
  }
  const found = world.threads.flatMap((thread): OthersThread[] => {
    const owner = owners.get(thread.environmentId);
    const project = shared.get(`${thread.environmentId}/${thread.projectId}`);
    if (!owner || !project || !here.has(project.repository)) return [];
    if (thread.archivedAt !== null || thread.deletedAt !== null) return [];
    if (!isListedThreadLineage(thread.lineage)) return [];
    const activity = stateOf(thread, world.now);
    if (activity === null) return [];
    const { instanceId, model } = thread.modelSelection;
    // Their device lists only the agents that it lends you, which may not include this one.
    const provider = world.providers
      .get(thread.environmentId)
      ?.find((entry) => entry.instanceId === instanceId);
    return [
      {
        key: `${thread.environmentId}/${thread.id}`,
        environment: thread.environmentId,
        thread: thread.id,
        ...project,
        ...owner,
        title: thread.title,
        agent: resolveProviderInstanceDisplayName(
          // An agent's ID is its driver's name, unless its owner added a second one.
          provider ?? { instanceId, driver: ProviderDriverKind.make(instanceId) },
        ),
        model,
        state: activity.state,
        branch: thread.branch,
        run: thread.latestRun?.runId ?? null,
        updatedAt: activity.at,
      },
    ];
  });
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
