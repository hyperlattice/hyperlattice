import { createEnvironmentRpcCommand, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import {
  ORCHESTRATION_V2_WS_METHODS,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2ThreadProjection,
} from "@t3tools/contracts";
import * as DateTime from "effect/DateTime";

import { connectionAtomRuntime } from "../../connection/runtime";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { findLatestTaskList } from "../../session-logic";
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

const writtenAt = ({ createdAt }: OrchestrationV2ConversationMessage) =>
  DateTime.toEpochMillis(createdAt);

/** The server gives the end of a long thread, with a few older messages after it. */
export function saidIn(records: OrchestrationV2ThreadProjection): NonNullable<Facts["said"]> {
  const start = records.runs.find(({ ordinal }) => ordinal === 1)?.userMessageId;
  let first: OrchestrationV2ConversationMessage | undefined;
  let last: OrchestrationV2ConversationMessage | undefined;
  let agent: OrchestrationV2ConversationMessage | undefined;
  for (const message of records.messages) {
    const { role, createdBy, notification, workflowScript, text } = message;
    if (role === "assistant") {
      if ((!agent || writtenAt(message) >= writtenAt(agent)) && text.trim()) agent = message;
      continue;
    }
    // Agents and the app also write in the user's place.
    if (role !== "user" || createdBy !== "user" || notification || workflowScript || !text.trim()) {
      continue;
    }
    if (message.id === start) first = message;
    if (!last || writtenAt(message) >= writtenAt(last)) last = message;
  }
  const plan = findLatestTaskList(records);
  const steps = plan?.status === "active" || plan?.status === "draft" ? plan.steps : [];
  return {
    first: first?.text ?? null,
    last: last === first ? null : (last?.text ?? null),
    open: steps.filter(({ status }) => status !== "completed").map(({ text }) => text),
    agent: agent?.text ?? null,
  };
}

/** `git status` can take long in a big folder, and the brief can do without it. */
const GIT_WAIT = 8000;
const tooSlow = () => new Promise<null>((resolve) => setTimeout(() => resolve(null), GIT_WAIT));

/** Reads a thread of this computer, once. */
export async function readFacts(thread: EnvironmentThreadShell): Promise<Facts> {
  const { environmentId, id: threadId, projectId } = thread;
  const project = readProject({ environmentId, projectId });
  const folder = thread.worktreePath ?? project?.workspaceRoot;
  const [said, finished, uncommitted] = await Promise.all([
    runAtomCommand(
      appAtomRegistry,
      readRecords,
      {
        environmentId,
        input: {
          threadId,
          fields: ["messages", "plans", "runs"],
          // Leaves out answers nobody sees here, and always has the latest prompt.
          acceptPrunedOffWindowMessages: true,
        },
      },
      { reportFailure: false, reportDefect: false },
    ).then((records) => (records._tag === "Success" ? saidIn(records.value) : null)),
    finishedFiles(environmentId, threadId),
    folder ? Promise.race([uncommittedFiles(environmentId, folder), tooSlow()]) : null,
  ]);
  return {
    title: thread.title,
    project: project?.title ?? null,
    repository: repositoryOf(project),
    branch: thread.branch,
    state: stateOf(thread),
    uncommitted,
    finished,
    said,
  };
}
