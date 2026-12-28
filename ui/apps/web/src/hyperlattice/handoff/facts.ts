import { createEnvironmentRpcCommand, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import {
  ORCHESTRATION_V2_WS_METHODS,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2PlanArtifact,
} from "@t3tools/contracts";

import { connectionAtomRuntime } from "../../connection/runtime";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { readProject } from "../../state/entities";
import { finishedFiles, uncommittedFiles } from "../activity/changes";
import { repositoryOf } from "../activity/others";
import type { Facts } from "./brief";

const readRecords = createEnvironmentRpcCommand(connectionAtomRuntime, {
  label: "hyperlattice:handoff:messages",
  tag: ORCHESTRATION_V2_WS_METHODS.getThreadProjection,
});

export function stateOf(thread: EnvironmentThreadShell) {
  if (thread.hasPendingApprovals) return "waiting for an approval";
  if (thread.hasPendingUserInput) return "waiting for an answer";
  if (isThreadWorking(thread)) return "still working";
  if (thread.latestRun === null) return "not started";
  return `last turn ${thread.latestRun.status.replaceAll("_", " ")}`;
}

type Written = Pick<
  OrchestrationV2ConversationMessage,
  "role" | "text" | "createdBy" | "notification" | "workflowScript"
>;

export function saidIn(
  messages: readonly Written[],
  plans: readonly OrchestrationV2PlanArtifact[],
): NonNullable<Facts["said"]> {
  const written = messages.filter(({ text }) => text.trim() !== "");
  // Agents and the app also write in the user's place.
  const asked = written.filter(
    ({ role, createdBy, notification, workflowScript }) =>
      role === "user" && createdBy === "user" && !notification && !workflowScript,
  );
  const plan = plans.findLast((entry) => entry.kind === "todo_list");
  const steps =
    plan?.kind === "todo_list" && (plan.status === "active" || plan.status === "draft")
      ? plan.steps
      : [];
  return {
    first: asked[0]?.text ?? null,
    last: asked.length > 1 ? (asked.at(-1)?.text ?? null) : null,
    open: steps.filter(({ status }) => status !== "completed").map(({ text }) => text),
    agent: written.findLast(({ role }) => role === "assistant")?.text ?? null,
  };
}

/** Reads a thread of this computer, once. */
export async function readFacts(thread: EnvironmentThreadShell): Promise<Facts> {
  const { environmentId, id: threadId, projectId } = thread;
  const project = readProject({ environmentId, projectId });
  const folder = thread.worktreePath ?? project?.workspaceRoot;
  const [records, finished, uncommitted] = await Promise.all([
    runAtomCommand(
      appAtomRegistry,
      readRecords,
      { environmentId, input: { threadId, fields: ["messages", "plans"] } },
      { reportFailure: false, reportDefect: false },
    ),
    finishedFiles(environmentId, threadId),
    folder ? uncommittedFiles(environmentId, folder) : null,
  ]);
  return {
    title: thread.title,
    project: project?.title ?? null,
    repository: repositoryOf(project),
    branch: thread.branch,
    state: stateOf(thread),
    uncommitted,
    finished,
    said: records._tag === "Success" ? saidIn(records.value.messages, records.value.plans) : null,
  };
}
