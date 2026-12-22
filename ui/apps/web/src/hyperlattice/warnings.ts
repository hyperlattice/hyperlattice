import type { LoopId, LoopView, ThreadId, Warning } from "./protocol";

/** A warning that people should see outside the loop's own page. */
export type Collision = { loop: LoopId; warning: Warning };

export const SEVERITIES = ["high", "medium", "low"] as const;

/** The warnings each thread is part of, worst first. Low ones only appear on a loop's page. */
export function collisionsOf(loops: Iterable<LoopView>) {
  const all = new Map<string, Collision>();
  for (const loop of loops) {
    for (const warning of loop.warnings) {
      // Two loops on one repository raise the same warning.
      if (warning.severity !== "low") all.set(warning.id, { loop: loop.id, warning });
    }
  }
  const worstFirst = [...all.values()].sort(
    ({ warning: a }, { warning: b }) =>
      SEVERITIES.indexOf(a.severity) - SEVERITIES.indexOf(b.severity) || b.at.localeCompare(a.at),
  );
  const byThread = new Map<ThreadId, Collision[]>();
  for (const collision of worstFirst) {
    for (const thread of [collision.warning.thread, collision.warning.other]) {
      const known = byThread.get(thread);
      if (known) known.push(collision);
      else byThread.set(thread, [collision]);
    }
  }
  return byThread;
}
