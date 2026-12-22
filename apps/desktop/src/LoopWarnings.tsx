import { useEffect, useRef } from "react";
import { CopyLink } from "./actions";
import type { Snapshot } from "./daemon";
import { distance } from "./format";
import type { Go } from "./links";
import type { LoopView, ThreadId, Warning } from "./protocol";
import { SEVERITIES } from "./warnings";
import { SeverityLabel, WarningText } from "./WarningBanner";

export function LoopWarnings({
  loop,
  wanted,
  snapshot,
  now,
  go,
}: {
  loop: LoopView;
  wanted: string | null;
  snapshot: Snapshot;
  now: number;
  go: Go;
}) {
  const sorted = SEVERITIES.flatMap((severity) =>
    loop.warnings
      .filter((warning) => warning.severity === severity)
      .sort((a, b) => b.at.localeCompare(a.at)),
  );
  return (
    <section>
      <h2>Warnings</h2>
      {wanted !== null && !loop.warnings.some(({ id }) => id === wanted) && (
        <p className="banner" role="status">
          The warning this link points to has ended. The threads no longer collide there.
        </p>
      )}
      {sorted.length === 0 && <p className="detail">No threads collide.</p>}
      <ul>
        {sorted.map((warning) => (
          <WarningItem
            key={warning.id}
            warning={warning}
            loop={loop}
            wanted={warning.id === wanted}
            snapshot={snapshot}
            now={now}
            go={go}
          />
        ))}
      </ul>
    </section>
  );
}

function WarningItem({
  warning,
  loop,
  wanted,
  snapshot,
  now,
  go,
}: {
  warning: Warning;
  loop: LoopView;
  wanted: boolean;
  snapshot: Snapshot;
  now: number;
  go: Go;
}) {
  const item = useRef<HTMLLIElement>(null);
  useEffect(() => {
    if (!wanted) return;
    item.current?.scrollIntoView({ block: "center" });
    item.current?.focus({ preventScroll: true });
  }, [wanted]);
  const open = (id: ThreadId, label: string) => {
    const thread = snapshot.threads.get(id);
    return (
      thread && (
        <button
          type="button"
          onClick={() =>
            go({ kind: "file", machine: thread.machine, thread: id, path: warning.path })
          }
        >
          {label}
        </button>
      )
    );
  };
  return (
    <li ref={item} tabIndex={-1} className={wanted ? "card wanted" : "card"}>
      <p>
        <SeverityLabel severity={warning.severity} />{" "}
        <WarningText warning={warning} self={null} snapshot={snapshot} />
      </p>
      <div className="row">
        {open(warning.thread, "Open the first thread")}
        {open(warning.other, "Open the second thread")}
        <CopyLink to={{ kind: "warning", loop: loop.id, warning: warning.id }} />
        <span className="detail">{distance(warning.at, now)}</span>
      </div>
    </li>
  );
}
