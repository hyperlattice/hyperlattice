import { minuteTick } from "@t3tools/client-runtime/clock";
import * as Schema from "effect/Schema";
import { useEffect, useReducer, useSyncExternalStore } from "react";
import {
  readLocalStorageValue,
  subscribeLocalStorageKey,
  useLocalStorage,
} from "~/hooks/useLocalStorage";
import {
  derivePhaseProgress,
  rememberProgress,
  type ProgressPhase,
  type ProgressThread,
} from "./progress";

const displayKey = "hyperlattice:progress-display:v1";
const displaySchema = Schema.Literals(["all", "measured", "hidden"]);
type ProgressDisplay = typeof displaySchema.Type;

export function useProgressDisplay() {
  return useLocalStorage<ProgressDisplay, ProgressDisplay>(displayKey, "all", displaySchema);
}

const subscribeDisplay = (refresh: () => void) => subscribeLocalStorageKey(displayKey, refresh);
const readDisplay = () =>
  readLocalStorageValue<ProgressDisplay, ProgressDisplay>(displayKey, "all", displaySchema);
const skipDisplay = () => () => {};
const hidden = () => "hidden" as const;

export function useDisplayedProgress(
  thread: ProgressThread | undefined,
  phase: ProgressPhase,
  override?: number | null,
) {
  // A supplied value replaces automatic progress. Null explicitly suppresses it.
  const active = override === undefined ? phase !== "idle" : override !== null;
  const snapshot = active ? readDisplay : hidden;
  const display = useSyncExternalStore(active ? subscribeDisplay : skipDisplay, snapshot, snapshot);
  const progress =
    thread && override === undefined && display !== "hidden"
      ? derivePhaseProgress(thread, phase, { hideTimeEstimates: display === "measured" })
      : null;
  const [, refresh] = useReducer((tick: number) => tick + 1, 0);
  const trackTime = display === "all" && progress?.phase === "working" && progress.visible;
  useEffect(() => {
    if (trackTime) return minuteTick.subscribe(refresh);
  }, [trackTime]);
  useEffect(() => {
    if (thread && progress) rememberProgress(thread, progress);
  }, [thread, progress]);
  const visible = progress?.visible ? progress : null;
  return {
    progress: visible,
    percent: display === "hidden" ? null : override ?? visible?.percent ?? null,
  };
}
