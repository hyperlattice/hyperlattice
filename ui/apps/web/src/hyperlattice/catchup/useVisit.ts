import { scopedThreadKey, scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { useEffect, useState } from "react";

import { useOwnerWindow } from "../../lib/ownerWindow";
import { readThreadShell } from "../../state/entities";
import { readVisit, saveVisit, type Visit } from "./visits";

/** Shorter than this, you still know what was going on. */
export const AWAY_MS = 10 * 60_000;

const time = (iso: string | null | undefined) => Date.parse(iso ?? "") || 0;

function arrive(environment: EnvironmentId, thread: ThreadId) {
  const ref = scopeThreadRef(environment, thread);
  const shell = readThreadShell(ref);
  const mark = time(shell?.lastVisitedAt);
  const arrived = Date.now();
  return {
    arrived,
    before: readVisit(scopedThreadKey(ref)),
    /** The server's mark, read before opening the thread moves it. */
    mark: mark ? ({ at: null, seen: mark } as Visit) : null,
    /** What happens later, you see happen. The thread's device may have a clock that is ahead. */
    until: Math.max(arrived, time(shell?.updatedAt)),
  };
}

/** This visit and the one before it. Coming back to a hidden window is a new visit too. */
export function useVisit(environment: EnvironmentId, thread: ThreadId) {
  const [visit, setVisit] = useState(() => arrive(environment, thread));
  const view = useOwnerWindow();
  useEffect(() => {
    const doc = view.document;
    const ref = scopeThreadRef(environment, thread);
    const leave = () => {
      const seen = time(readThreadShell(ref)?.updatedAt);
      if (seen) saveVisit(scopedThreadKey(ref), Date.now(), seen);
    };
    const leaveShown = () => {
      if (!doc.hidden) leave();
    };
    const changed = () => {
      if (doc.hidden) return leave();
      const next = arrive(environment, thread);
      if (next.before?.at && next.arrived - next.before.at >= AWAY_MS) setVisit(next);
    };
    doc.addEventListener("visibilitychange", changed);
    view.addEventListener("pagehide", leaveShown);
    return () => {
      doc.removeEventListener("visibilitychange", changed);
      view.removeEventListener("pagehide", leaveShown);
      leaveShown();
    };
  }, [environment, thread, view]);
  return visit;
}
