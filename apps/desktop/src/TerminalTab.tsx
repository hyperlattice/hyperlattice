import type { Snapshot } from "./daemon";
import type { Thread } from "./protocol";

/** The terminal a thread runs in, or a new one in its folder. Only for threads on this machine. */
export function TerminalTab(_props: { thread: Thread; snapshot: Snapshot }) {
  return <div className="empty">Not built yet.</div>;
}
