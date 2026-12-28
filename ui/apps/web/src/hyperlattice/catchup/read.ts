import { createEnvironmentRpcCommand, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import { type EnvironmentId, ORCHESTRATION_V2_WS_METHODS, type ThreadId } from "@t3tools/contracts";

import { connectionAtomRuntime } from "../../connection/runtime";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { threadEnvironment } from "../../state/threads";
import { filesSince } from "./summary";

const readCheckpoints = createEnvironmentRpcCommand(connectionAtomRuntime, {
  label: "hyperlattice:catchup:checkpoints",
  tag: ORCHESTRATION_V2_WS_METHODS.getThreadProjection,
});
const quiet = { reportFailure: false, reportDefect: false };

/** What the turns that ended after `after` changed. `null` if it can't be read. */
export async function changedSince(
  environmentId: EnvironmentId,
  threadId: ThreadId,
  after: number,
): Promise<string[] | null> {
  const result = await runAtomCommand(
    appAtomRegistry,
    readCheckpoints,
    { environmentId, input: { threadId, fields: ["checkpoints"] } },
    quiet,
  );
  return result._tag === "Success" ? filesSince(result.value.checkpoints, after) : null;
}

/** A long thread opens with only its end. This adds the part around an older message. */
export async function loadAround(
  environmentId: EnvironmentId,
  threadId: ThreadId,
  throughEntryId: string,
) {
  await runAtomCommand(
    appAtomRegistry,
    threadEnvironment.loadEarlierHistory,
    { environmentId, input: { threadId, throughEntryId, detach: true } },
    quiet,
  );
}
