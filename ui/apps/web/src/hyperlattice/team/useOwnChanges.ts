import { useEffect, useEffectEvent, useState } from "react";

import { useOwnerWindow } from "../../lib/ownerWindow";
import { REFRESH_MS, sameChanges } from "../activity/ActivityRelay";
import { makeChangeReader } from "../activity/changes";
import type { Changes, OthersThread } from "../activity/others";
import { whileShown } from "../whileShown";
import type { TeamThread } from "./team";

/** Each one costs a query, and a `git status` for its checkout. */
const MAX_THREADS = 8;
const NONE: ReadonlyMap<string, Changes> = new Map();

/**
 * Check visible work first. If only a teammate's rows show, they still need comparisons against
 * your work in the same repository.
 */
export function useOwnChanges(
  shown: ReadonlySet<TeamThread>,
  working: readonly TeamThread[],
  repositories: ReadonlySet<string>,
): ReadonlyMap<string, Changes> {
  const [changes, setChanges] = useState(NONE);
  const [refresh] = useState(() => makeChangeReader());
  const doc = useOwnerWindow().document;
  const asked: OthersThread[] = [];
  const theirs = new Set<string | null>();
  for (const { owner, repository } of shown) if (!owner.you) theirs.add(repository);
  const collect = (rows: Iterable<TeamThread>, hidden: boolean) => {
    for (const row of rows) {
      if (asked.length === MAX_THREADS) break;
      const { repository, owner, state } = row;
      if (!owner.you || state !== "working" || !repository || !repositories.has(repository)) {
        continue;
      }
      if (hidden && (shown.has(row) || !theirs.has(repository))) continue;
      asked.push({ ...row, repository });
    }
  };
  collect(shown, false);
  if (theirs.size) collect(working, true);
  // Rows move while agents work. That alone is no reason to read again.
  asked.sort((a, b) => (a.key < b.key ? -1 : 1));
  const signature = JSON.stringify(
    asked.map(({ key, run, folder, repository }) => [key, run, folder, repository]),
  );
  const read = useEffectEvent(() => refresh(asked, Date.now()));
  useEffect(() => {
    if (signature === "[]") {
      // Release the checkpoint paths as soon as the last comparison disappears.
      void refresh([], Date.now(), false);
      setChanges(NONE);
      return;
    }
    let stopped = false;
    const stop = whileShown(
      async () => {
        const found = await read();
        if (!stopped) setChanges((before) => (sameChanges(before, found) ? before : found));
      },
      REFRESH_MS,
      doc,
    );
    return () => {
      stopped = true;
      stop();
    };
  }, [signature, doc, refresh]);
  // The last answer stands until the next one, so that warnings don't go away and come back
  // each time an agent starts or ends a turn.
  return signature === "[]" ? NONE : changes;
}
