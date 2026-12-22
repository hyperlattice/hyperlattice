import { useState } from "react";
import { CopyLink } from "./actions";
import type { Snapshot } from "./daemon";
import type { Go } from "./links";
import { threadPhrase } from "./people";
import type { Severity, Thread, ThreadId, Warning } from "./protocol";

const SEVERITY_NAMES = {
  high: "High",
  medium: "Medium",
  low: "Low",
} satisfies Record<Severity, string>;

export function SeverityLabel({ severity }: { severity: Severity }) {
  return <span className={`severity ${severity}`}>{SEVERITY_NAMES[severity]}</span>;
}

/** Says in one sentence who collides where. `self` is the thread the reader is looking at. */
export function WarningText({
  warning,
  self,
  snapshot,
}: {
  warning: Warning;
  self: ThreadId | null;
  snapshot: Snapshot;
}) {
  const name = (id: ThreadId) => (id === self ? "this thread" : threadPhrase(id, snapshot));
  const start = (id: ThreadId) => {
    const text = name(id);
    return <b>{text.charAt(0).toUpperCase() + text.slice(1)}</b>;
  };
  const path = <code>{warning.path}</code>;
  const { thread, other } = warning;
  // Where both do the same, the thread that the reader doesn't know yet comes first.
  const [first, second] = thread === self ? [other, thread] : [thread, other];
  switch (warning.kind) {
    case "lines":
      return (
        <span className="sentence">
          {start(first)} and {name(second)} change the same lines of {path}.
        </span>
      );
    case "file":
      return (
        <span className="sentence">
          {start(first)} and {name(second)} both change {path}.
        </span>
      );
    case "claim":
      return (
        <span className="sentence">
          {start(thread)} writes to {path}, which {name(other)} claimed.
        </span>
      );
    case "read":
      return (
        <span className="sentence">
          {start(thread)} changed {path}, which {name(other)} read recently.
        </span>
      );
    default: {
      const _exhaustive: never = warning.kind;
      return _exhaustive;
    }
  }
}

/** The collisions of the thread on screen, worst first. */
export function WarningBanner({
  thread,
  snapshot,
  go,
}: {
  thread: Thread;
  snapshot: Snapshot;
  go: Go;
}) {
  const [all, setAll] = useState(false);
  const collisions = snapshot.collisions.get(thread.id) ?? [];
  const shown = all ? collisions : collisions.slice(0, 1);
  const more = collisions.length - 1;
  return (
    // Stays in place without warnings, so that screen readers announce the first one.
    <section className="warnings" aria-label="Warnings" aria-live="polite">
      {shown.map(({ loop, warning }) => {
        const other = snapshot.threads.get(
          warning.thread === thread.id ? warning.other : warning.thread,
        );
        return (
          <div key={warning.id} className="warning">
            <SeverityLabel severity={warning.severity} />
            <WarningText warning={warning} self={thread.id} snapshot={snapshot} />
            <span className="spacer" />
            {other && (
              <button
                type="button"
                onClick={() =>
                  go({ kind: "file", machine: other.machine, thread: other.id, path: warning.path })
                }
              >
                Open the other thread
              </button>
            )}
            <button
              type="button"
              onClick={() => go({ kind: "warning", loop, warning: warning.id })}
            >
              Open in the loop
            </button>
            <CopyLink to={{ kind: "warning", loop, warning: warning.id }} />
          </div>
        );
      })}
      {more > 0 && (
        <button type="button" className="more" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? "Show only the first" : `Show ${more} more`}
        </button>
      )}
    </section>
  );
}
