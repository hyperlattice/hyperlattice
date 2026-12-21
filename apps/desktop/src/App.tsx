import { useEffect, useMemo, useState } from "react";
import { AuthorColors } from "./authors";
import { DiffTab } from "./DiffTab";
import { daemon, type Snapshot, useDaemon } from "./daemon";
import { TOOL_NAMES, worktreeName } from "./format";
import { LiveTab } from "./LiveTab";
import type { Thread, ThreadId } from "./protocol";
import { SettingsPage } from "./SettingsPage";
import { Sidebar } from "./Sidebar";

const CLOCK_MS = 20_000;

function useNow() {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), CLOCK_MS);
    return () => clearInterval(timer);
  }, []);
  return now;
}

export function App() {
  const snapshot = useDaemon();
  const now = useNow();
  const [chosen, setChosen] = useState<ThreadId | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);

  useEffect(() => void daemon.connect({ start: true }), []);

  const threads = useMemo(
    () =>
      [...snapshot.threads.values()].sort((a, b) => b.updated_at.localeCompare(a.updated_at)),
    [snapshot.threads],
  );
  // Without a choice, this is the most recent thread at startup. It then stays put, because
  // the view must not jump whenever another agent does something.
  const [first] = threads;
  useEffect(() => {
    if (first) setChosen((chosen) => chosen ?? first.id);
  }, [first]);
  const thread = chosen ? snapshot.threads.get(chosen) : undefined;

  return (
    <div className="app">
      <Sidebar
        snapshot={snapshot}
        threads={threads}
        selected={chosen}
        now={now}
        settingsOpen={settingsOpen}
        onSelect={(id) => {
          setChosen(id);
          setSettingsOpen(false);
        }}
        onSettings={() => setSettingsOpen(!settingsOpen)}
      />
      <main>
        <LinkBanner link={snapshot.link} />
        {settingsOpen && snapshot.settings ? (
          <SettingsPage snapshot={snapshot} settings={snapshot.settings} />
        ) : thread ? (
          <ThreadView key={thread.id} thread={thread} snapshot={snapshot} />
        ) : (
          snapshot.link.kind === "live" && (
            <div className="empty">
              <h1>No agent threads yet</h1>
              <p>
                Start one in T3 Code, Claude Code, Codex, Cursor or Devin. It appears here within a
                few seconds, along with every file it changes.
              </p>
            </div>
          )
        )}
      </main>
    </div>
  );
}

function LinkBanner({ link }: { link: Snapshot["link"] }) {
  switch (link.kind) {
    case "live":
      return null;
    case "connecting":
      return <p className="banner">Starting the daemon…</p>;
    case "stopped":
    case "failed":
      return (
        <p className="banner problem" role="alert">
          <span>
            {link.kind === "stopped"
              ? "The daemon has stopped, so new changes are not being recorded."
              : link.message}
          </span>
          <button type="button" onClick={() => void daemon.connect({ start: true })}>
            {link.kind === "stopped" ? "Start it" : "Try again"}
          </button>
        </p>
      );
    default: {
      const _exhaustive: never = link;
      return _exhaustive;
    }
  }
}

const TABS = [
  { id: "live", name: "Live" },
  { id: "diff", name: "Diff" },
] as const;

function ThreadView({ thread, snapshot }: { thread: Thread; snapshot: Snapshot }) {
  const [tab, setTab] = useState<(typeof TABS)[number]["id"]>("live");
  const [colors] = useState(() => new AuthorColors(thread.id));
  const places = thread.worktrees.flatMap((id) => {
    const tree = snapshot.worktrees.get(id);
    return tree ? [worktreeName(tree)] : [];
  });
  const Tab = tab === "live" ? LiveTab : DiffTab;

  return (
    <>
      <header>
        <h1 title={thread.title}>{thread.title}</h1>
        <p className="detail" title={thread.cwd}>
          {TOOL_NAMES[thread.tool]} · {places.join(", ") || thread.cwd} ·{" "}
          {thread.state === "working" ? "working" : "idle"}
        </p>
        <div className="tabs" role="tablist" aria-label="Thread views">
          {TABS.map(({ id, name }) => (
            <button
              key={id}
              type="button"
              role="tab"
              id={`tab-${id}`}
              aria-selected={tab === id}
              aria-controls="tab-panel"
              onClick={() => setTab(id)}
            >
              {name}
            </button>
          ))}
        </div>
      </header>
      <div id="tab-panel" className="panel" role="tabpanel" aria-labelledby={`tab-${tab}`}>
        <Tab thread={thread} snapshot={snapshot} colors={colors} />
      </div>
    </>
  );
}
