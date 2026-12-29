import type { AppId } from "../apps/apps";

/** A thread as the daemon knows it. See `Thread` in crates/core. */
export type Session = {
  id: string;
  machine: string;
  native_id: string;
  title: string;
  /** The app that it is in. An agent in a terminal counts as its own app. */
  tool: string;
  /** What does the work there, if the app has several. */
  agent?: string | null;
  state: string;
  is_subagent?: boolean;
  cwd?: string | null;
  updated_at: string;
};
export type Machine = { id: string; name: string; owner: string | null; online: boolean };

/** One line of the list. Only plain values, so that a line that says the same isn't drawn again. */
export type Recent = {
  key: string;
  title: string;
  /** The app that it is in. */
  app: string;
  appId: AppId | null;
  /** Present only on fresh, local rows. Cached and linked sessions open the transcript. */
  nativeId?: string;
  /** Its folder, and whose computer it is on if that isn't this one. */
  place: string;
  at: string;
  busy: boolean;
  /** Whose answer it waits for: yours, or that of whoever has the computer. */
  needs: string | null;
  path: string;
};

export const DAYS = 7;

/** What an app is called here, and its ID in the list of apps. */
const TOOLS: Record<string, { name: string; app: string | null }> = {
  t3_code: { name: "T3 Code", app: "t3code" },
  claude_code: { name: "Claude", app: "claude" },
  codex: { name: "Codex", app: "codex" },
  cursor: { name: "Cursor", app: "cursor" },
  devin: { name: "Devin", app: "devin" },
  pi: { name: "Pi", app: null },
};

/** The app that a thread is in. */
export const appOf = ({ tool, agent }: Pick<Session, "tool" | "agent">) =>
  TOOLS[tool] ?? TOOLS[agent ?? ""] ?? { name: "Another app", app: null };

const folderOf = (path: string | null | undefined) =>
  path?.split(/[\\/]/).findLast((part) => part !== "") ?? "";

/**
 * Your threads in other apps of the last days, newest first. Someone else's is only here while it
 * works. `own` are the sessions that Hyperlattice runs itself, which are threads of its own.
 */
export function recentIn(
  threads: readonly Session[],
  machines: readonly Machine[],
  own: readonly string[],
  now = Date.now(),
): Recent[] {
  const known = new Map(machines.map((machine) => [machine.id, machine]));
  const here = machines[0]?.id;
  const oldest = now - DAYS * 24 * 60 * 60 * 1000;
  const seen = new Set(own.map((id) => JSON.stringify([here, id])));
  return threads
    .flatMap((thread): (Recent & { time: number })[] => {
      const { id, native_id, title, state, cwd, updated_at } = thread;
      const machine = known.get(thread.machine);
      const active = state === "working" || state === "blocked";
      const time = Date.parse(updated_at);
      if (
        !machine ||
        thread.is_subagent ||
        native_id.startsWith("thread:subagent:") ||
        !(time >= oldest) ||
        (machine.owner !== null && !(active && machine.online))
      )
        return [];
      // Peers withhold the IDs that agents gave. The daemon's own stays the same.
      const key = JSON.stringify([machine.id, native_id || id]);
      if (seen.has(key)) return [];
      seen.add(key);
      const app = appOf(thread);
      const where = machine.id === here ? null : (machine.owner ?? machine.name);
      return [
        {
          key,
          title: title.trim() || "Untitled thread",
          app: app.name,
          // The app is on that computer, not on this one.
          appId: machine.id === here ? (app.app as AppId | null) : null,
          ...(machine.id === here && machine.owner === null && machine.online && native_id
            ? { nativeId: native_id }
            : {}),
          place: [folderOf(cwd), where].filter(Boolean).join(" · "),
          at: updated_at,
          busy: state === "working" && machine.online,
          needs: state === "blocked" && machine.online ? (machine.owner ?? "you") : null,
          path: `/apps?${new URLSearchParams({ session: id, machine: machine.id }).toString()}`,
          time,
        },
      ];
    })
    .toSorted((a, b) => b.time - a.time)
    .map(({ time: _, ...row }) => row);
}
