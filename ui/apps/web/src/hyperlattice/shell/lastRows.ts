import * as v from "valibot";

import type { AppId } from "../apps/apps";
import { DAYS, type Machine, type Recent } from "./recentThreads";

const KEY = "hyperlattice:recent:v1";
/** As many as the list shows at first. */
const KEPT = 30;

const row = v.object({
  key: v.string(),
  title: v.string(),
  app: v.string(),
  appId: v.nullable(v.custom<AppId>((id) => typeof id === "string")),
  place: v.string(),
  at: v.pipe(v.string(), v.isoTimestamp()),
  busy: v.literal(false),
  needs: v.null(),
  path: v.pipe(v.string(), v.startsWith("/apps?")),
});

/** Keeps the rows for the next start. Not those of other people: they only share while they work. */
export function rememberRows(rows: readonly Recent[], machines: readonly Machine[]) {
  const yours = machines.filter(({ owner }) => owner === null).map(({ id }) => id);
  const kept: Recent[] = [];
  for (const entry of rows) {
    const machine = new URLSearchParams(entry.path.split("?")[1]).get("machine");
    if (machine === null || !yours.includes(machine)) continue;
    // Nobody knows whether they still work by then.
    const { nativeId: _, ...cached } = entry;
    kept.push({ ...cached, busy: false, needs: null });
    if (kept.length === KEPT) break;
  }
  try {
    localStorage.setItem(KEY, JSON.stringify(kept));
  } catch {
    // The list comes a moment later next time.
  }
}

export function lastRows(): Recent[] {
  const oldest = Date.now() - DAYS * 24 * 60 * 60 * 1000;
  try {
    const kept = v.parse(v.array(row), JSON.parse(localStorage.getItem(KEY) ?? "[]"));
    return kept.filter(({ at }) => Date.parse(at) >= oldest);
  } catch {
    return [];
  }
}
