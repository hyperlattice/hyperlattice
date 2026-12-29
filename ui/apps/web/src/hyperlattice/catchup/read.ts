import { createEnvironmentRpcCommand, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import { type EnvironmentId, ORCHESTRATION_V2_WS_METHODS, type ThreadId } from "@t3tools/contracts";

import { connectionAtomRuntime } from "../../connection/runtime";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { threadEnvironment } from "../../state/threads";
import { filesSince } from "./summary";

/** As many as the strip names, also in its tooltip. A long absence can change thousands. */
const MAX_PATHS = 30;

const readCheckpoints = createEnvironmentRpcCommand(connectionAtomRuntime, {
  label: "hyperlattice:catchup:checkpoints",
  tag: ORCHESTRATION_V2_WS_METHODS.getThreadProjection,
});
const quiet = { reportFailure: false, reportDefect: false };

export type Changed = {
  /** The first of them. */
  paths: readonly string[];
  count: number;
};

/** What the turns that ended after `after` changed. `null` if it can't be read. */
export async function changedSince(
  environmentId: EnvironmentId,
  threadId: ThreadId,
  after: number,
): Promise<Changed | null> {
  const result = await runAtomCommand(
    appAtomRegistry,
    readCheckpoints,
    { environmentId, input: { threadId, fields: ["checkpoints"] } },
    quiet,
  );
  if (result._tag !== "Success") return null;
  return filesSince(result.value.checkpoints, after, MAX_PATHS);
}

/**
 * A long thread opens with only its end. This adds the part around an older message. Says no if it
 * can't be loaded.
 */
export async function loadAround(
  environmentId: EnvironmentId,
  threadId: ThreadId,
  throughEntryId: string,
): Promise<boolean> {
  const result = await runAtomCommand(
    appAtomRegistry,
    threadEnvironment.loadEarlierHistory,
    { environmentId, input: { threadId, throughEntryId, detach: true } },
    quiet,
  );
  return result._tag === "Success" && result.value._tag !== "error";
}
