import type { Snapshot } from "./daemon";
import type { Thread } from "./protocol";

/** The web app a thread runs in, such as T3 Code. Only for threads on this machine. */
export function EnvironmentTab(_props: { thread: Thread; snapshot: Snapshot }) {
  return <div className="empty">Not built yet.</div>;
}
