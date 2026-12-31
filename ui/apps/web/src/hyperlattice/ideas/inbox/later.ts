import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { useEffect, useMemo } from "react";

import { useSnoozeWakeClock } from "../../../components/Sidebar.logic";
import { useLocalStorage, writeLocalStorageValue } from "../../../hooks/useLocalStorage";
import { entryKey, partitionInboxThreads } from "./inbox";
import { empty, key, schema } from "./laterStorage";

export function useInboxGroups(threads: readonly EnvironmentThreadShell[]) {
  const [later] = useLocalStorage(key, empty, schema);
  const wake = useSnoozeWakeClock(threads);
  const groups = useMemo(
    () => partitionInboxThreads(threads, later, new Date(Math.max(wake, Date.now())).toISOString()),
    [threads, later, wake],
  );

  // Other realms and collapsed projects may be absent from this view.
  useEffect(() => {
    if (Object.keys(later).length === 0) return;
    const deferred = new Set(groups.later);
    const stale: string[] = [];
    for (const thread of threads) {
      const id = entryKey(thread);
      if (later[id] !== undefined && !deferred.has(thread)) stale.push(id);
    }
    if (!stale.length) return;
    writeLocalStorageValue(
      key,
      (current) => {
        const next = { ...current };
        for (const id of stale) {
          if (current[id] === later[id]) delete next[id];
        }
        return next;
      },
      empty,
      schema,
      { keepRejected: true },
    );
  }, [threads, groups, later]);
  return groups;
}

export function setLater(id: string, version: string, defer: boolean) {
  writeLocalStorageValue(
    key,
    (current) => {
      if (defer) return { ...current, [id]: version };
      if (current[id] !== version) return current;
      const next = { ...current };
      delete next[id];
      return next;
    },
    empty,
    schema,
    { keepRejected: true },
  );
}
