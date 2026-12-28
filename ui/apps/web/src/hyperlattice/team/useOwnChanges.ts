import { useEffect, useEffectEvent, useState } from "react";

import { useOwnerWindow } from "../../lib/ownerWindow";
import { REFRESH_MS } from "../activity/ActivityRelay";
import { makeChangeReader } from "../activity/changes";
import type { Changes, OthersThread } from "../activity/others";
import { whileShown } from "../whileShown";
import type { TeamThread } from "./team";

/** Each one costs a query, and a `git status` for its checkout. */
const MAX_THREADS = 8;
const NONE: ReadonlyMap<string, Changes> = new Map();

/**
 * Check visible work first. If the filter only shows a teammate, their rows still need
 * comparisons against your work in the same repository.
 */
export function useOwnChanges(
  shown: readonly TeamThread[],
  working: readonly TeamThread[],
  repositories: ReadonlySet<string>,
): ReadonlyMap<string, Changes> {
  const [snapshot, setSnapshot] = useState({ signature: "", changes: NONE });
  const [refresh] = useState(() => makeChangeReader());
  const doc = useOwnerWindow().document;
  const asked: OthersThread[] = [];
  const visible = new Set(shown);
  const theirs = new Set(shown.filter(({ owner }) => !owner.you).map((row) => row.repository));
  const collect = (rows: readonly TeamThread[], hidden: boolean) => {
    for (const row of rows) {
      if (asked.length === MAX_THREADS) break;
      const { repository, owner, state } = row;
      if (!owner.you || state !== "working" || !repository || !repositories.has(repository)) {
        continue;
      }
      if (hidden && (visible.has(row) || !theirs.has(repository))) continue;
      asked.push({ ...row, repository });
    }
  };
  collect(shown, false);
  if (theirs.size) collect(working, true);
  const signature = JSON.stringify(
    asked.map(({ key, run, folder, repository }) => [key, run, folder, repository]),
  );
  const read = useEffectEvent(() => refresh(asked, Date.now()));
  useEffect(() => {
    if (signature === "[]") return;
    let stopped = false;
    const stop = whileShown(
      async () => {
        const found = await read();
        if (!stopped) setSnapshot({ signature, changes: found });
      },
      REFRESH_MS,
      doc,
    );
    return () => {
      stopped = true;
      stop();
    };
  }, [signature, doc]);
  return signature === snapshot.signature ? snapshot.changes : NONE;
}
