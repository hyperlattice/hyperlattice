import { type KeyboardEvent, useState } from "react";
import { CopyLink } from "./actions";
import { AuthorColors } from "./authors";
import { DiffTab } from "./DiffTab";
import type { Snapshot } from "./daemon";
import { EnvironmentTab } from "./EnvironmentTab";
import { ForkPanel, useFork } from "./ForkPanel";
import { distance, stateName, TOOL_NAMES, worktreeName } from "./format";
import { LiveTab } from "./LiveTab";
import type { Go, Page } from "./links";
import { OpenIn } from "./OpenIn";
import { isHere, personOf } from "./people";
import type { Thread } from "./protocol";
import { TerminalTab } from "./TerminalTab";
import { WarningBanner } from "./WarningBanner";

type Tab = "live" | "diff" | "environment" | "terminal";

const TAB_NAMES = {
  live: "Live",
  diff: "Diff",
  environment: "Environment",
  terminal: "Terminal",
} satisfies Record<Tab, string>;

const EVERYWHERE = ["live", "diff"] as const;
/** The last two reach into the machine, which nobody else may do. */
const OWN = ["live", "diff", "environment", "terminal"] as const;

export function ThreadView({
  thread,
  page,
  snapshot,
  now,
  go,
}: {
  thread: Thread;
  page: Extract<Page, { thread: unknown }>;
  snapshot: Snapshot;
  now: number;
  go: Go;
}) {
  const [tab, setTab] = useState<Tab>(page.kind === "file" ? "diff" : "live");
  const [colors] = useState(() => new AuthorColors(thread.id));
  const fork = useFork(thread.id);
  const own = isHere(snapshot, thread.machine);
  const machine = snapshot.machines.get(thread.machine);
  const trees = thread.worktrees.flatMap((id) => snapshot.worktrees.get(id) ?? []);
  const [tree] = trees;
  const about = [
    TOOL_NAMES[thread.tool],
    trees.map(worktreeName).join(", ") || thread.cwd,
    !own && personOf(machine),
    (own || machine?.online) && stateName(thread.state, own ? null : personOf(machine)),
  ].filter(Boolean);
  const tabs: readonly Tab[] = own ? OWN : EVERYWHERE;

  const moveTab = (event: KeyboardEvent<HTMLElement>) => {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    const next = tabs[(tabs.indexOf(tab) + step + tabs.length) % tabs.length];
    if (step === 0 || !next) return;
    setTab(next);
    document.getElementById(`tab-${next}`)?.focus();
  };

  return (
    <>
      <header>
        <div className="heading">
          <h1 title={thread.title}>{thread.title}</h1>
          {own && tree && <OpenIn worktree={tree} />}
          {!own && (
            <button type="button" disabled={fork.busy} onClick={fork.start}>
              Continue in my tool
            </button>
          )}
          <CopyLink to={{ kind: "thread", machine: thread.machine, thread: thread.id }} />
        </div>
        <p className="detail" title={thread.cwd ?? undefined}>
          {about.join(" · ")}
        </p>
        <div className="tabs" role="tablist" aria-label="Thread views" onKeyDown={moveTab}>
          {tabs.map((id) => (
            <button
              key={id}
              type="button"
              role="tab"
              id={`tab-${id}`}
              aria-selected={tab === id}
              aria-controls="tab-panel"
              tabIndex={tab === id ? 0 : -1}
              onClick={() => setTab(id)}
            >
              {TAB_NAMES[id]}
            </button>
          ))}
        </div>
      </header>
      {!own && machine && !machine.online && (
        <p className="banner" role="status">
          {machine.name} is offline.{" "}
          {machine.last_seen && `Last seen ${distance(machine.last_seen, now)}. `}
          New changes appear when it is back.
        </p>
      )}
      <ForkPanel fork={fork} />
      <WarningBanner thread={thread} snapshot={snapshot} go={go} />
      <div id="tab-panel" className="panel" role="tabpanel" aria-labelledby={`tab-${tab}`}>
        {tab === "live" ? (
          <LiveTab
            thread={thread}
            snapshot={snapshot}
            colors={colors}
            start={page.kind === "change" ? page.seq : null}
            now={now}
          />
        ) : tab === "diff" ? (
          <DiffTab
            thread={thread}
            snapshot={snapshot}
            colors={colors}
            file={page.kind === "file" ? page.path : null}
          />
        ) : tab === "environment" ? (
          <EnvironmentTab thread={thread} snapshot={snapshot} />
        ) : (
          <TerminalTab thread={thread} snapshot={snapshot} />
        )}
      </div>
    </>
  );
}
