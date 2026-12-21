import { useState } from "react";
import type { Snapshot } from "./daemon";
import { ago, TOOL_NAMES } from "./format";
import type { Thread, ThreadId, Tool } from "./protocol";

const RECENT_MS = 24 * 60 * 60 * 1000;

/** Newest first, grouped by the tool people run the thread in. */
function byTool(threads: Thread[]) {
  const groups = new Map<Tool, Thread[]>();
  for (const thread of threads) {
    const group = groups.get(thread.tool);
    if (group) group.push(thread);
    else groups.set(thread.tool, [thread]);
  }
  return [...groups];
}

export function Sidebar({
  snapshot,
  threads,
  selected,
  now,
  settingsOpen,
  onSelect,
  onSettings,
}: {
  snapshot: Snapshot;
  threads: Thread[];
  selected: ThreadId | null;
  now: number;
  settingsOpen: boolean;
  onSelect: (id: ThreadId) => void;
  onSettings: () => void;
}) {
  const [showOlder, setShowOlder] = useState(false);
  const { link, status, worktrees } = snapshot;
  const recent = threads.filter(
    (thread) => thread.state === "working" || now - Date.parse(thread.updated_at) < RECENT_MS,
  );
  const older = threads.length - recent.length;

  return (
    <nav className="sidebar" aria-label="Threads">
      <div className="machines">
        <h2 className="machine">
          <span className={link.kind === "live" ? "dot online" : "dot"} />
          {status?.machine.name ?? "This machine"}
          {status?.paused && <span className="badge">Paused</span>}
        </h2>
        {byTool(showOlder ? threads : recent).map(([tool, threads]) => (
          <section key={tool}>
            <h3>{TOOL_NAMES[tool]}</h3>
            <ul>
              {threads.map((thread) => {
                const [first] = thread.worktrees;
                const repo = first && worktrees.get(first)?.repo.name;
                return (
                  <li key={thread.id}>
                    <button
                      type="button"
                      className="thread"
                      aria-current={!settingsOpen && thread.id === selected}
                      title={thread.title}
                      onClick={() => onSelect(thread.id)}
                    >
                      <span className={`dot ${thread.state}`} />
                      <span className="title">{thread.title}</span>
                      <span className="detail">
                        {thread.state === "working" ? "Working" : ago(thread.updated_at, now)}
                        {repo && ` · ${repo}`}
                      </span>
                    </button>
                  </li>
                );
              })}
            </ul>
          </section>
        ))}
        {older > 0 && (
          <button type="button" className="more" onClick={() => setShowOlder(!showOlder)}>
            {showOlder ? "Hide older threads" : `Show ${older} older`}
          </button>
        )}
      </div>
      <button
        type="button"
        className="settings-button"
        aria-current={settingsOpen}
        onClick={onSettings}
      >
        Settings
      </button>
    </nav>
  );
}
