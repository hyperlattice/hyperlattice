import {
  FileDiff,
  History,
  type LucideIcon,
  MonitorPlay,
  SquareTerminal,
  X,
} from "lucide-react";
import { type PointerEvent, useState } from "react";
import { CopyLink } from "./actions";
import { AuthorColors } from "./authors";
import { ChatView } from "./ChatView";
import { DiffTab } from "./DiffTab";
import type { Snapshot } from "./daemon";
import { EnvironmentTab } from "./EnvironmentTab";
import { ForkPanel, useFork } from "./ForkPanel";
import { distance, TOOL_NAMES, worktreeName } from "./format";
import { LiveTab } from "./LiveTab";
import type { Go, Page } from "./links";
import { OpenIn } from "./OpenIn";
import { isHere, personOf } from "./people";
import type { Thread } from "./protocol";
import { ShareChat } from "./ShareChat";
import { TerminalTab } from "./TerminalTab";
import { useChat } from "./useChat";
import { WarningBanner } from "./WarningBanner";

type Panel = "diff" | "live" | "environment" | "terminal";

const PANELS = {
  diff: { name: "Diff", icon: FileDiff },
  live: { name: "Edits", icon: History },
  environment: { name: "Preview", icon: MonitorPlay },
  terminal: { name: "Terminal", icon: SquareTerminal },
} satisfies Record<Panel, { name: string; icon: LucideIcon }>;

const EVERYWHERE = ["diff", "live"] as const;
/** The last two reach into the machine, which nobody else may do. */
const OWN = ["diff", "live", "environment", "terminal"] as const;

const LEAST_WIDTH = 320;
/** Stays the same from thread to thread. */
let lastPanel: Panel | null = null;
let lastWidth = 560;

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
  const own = isHere(snapshot, thread.machine);
  const panels: readonly Panel[] = own ? OWN : EVERYWHERE;
  const [panel, setPanel] = useState<Panel | null>(() => {
    if (page.kind === "file") return "diff";
    if (page.kind === "change") return "live";
    return lastPanel && panels.includes(lastPanel) ? lastPanel : null;
  });
  const [width, setWidth] = useState(lastWidth);
  const [colors] = useState(() => new AuthorColors(thread.id));
  const fork = useFork(thread.id);
  const { chat, problem, loadEarlier } = useChat(thread, own, snapshot);
  const machine = snapshot.machines.get(thread.machine);
  const trees = thread.worktrees.flatMap((id) => snapshot.worktrees.get(id) ?? []);
  const [tree] = trees;
  const about = [
    own ? machine?.name : `${personOf(machine)} on ${machine?.name ?? "another machine"}`,
    trees.map(worktreeName).join(", ") || thread.cwd,
    TOOL_NAMES[thread.tool],
  ].filter(Boolean);

  const show = (next: Panel | null) => {
    lastPanel = next;
    setPanel(next);
  };
  const resize = (event: PointerEvent<HTMLElement>) => {
    if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
    const room = window.innerWidth - event.clientX;
    lastWidth = Math.max(LEAST_WIDTH, Math.min(room, window.innerWidth * 0.65));
    setWidth(lastWidth);
  };

  return (
    <>
      <header className="topbar">
        <div className="title">
          <h1 title={thread.title}>{thread.title}</h1>
          <p className="detail" title={thread.cwd ?? undefined}>
            {about.join(" · ")}
          </p>
        </div>
        {chat && chat.viewers.length > 0 && <Viewers names={chat.viewers} />}
        {!own && chat && (
          <span className="joined">
            <span className="dot working" /> Joined live
          </span>
        )}
        {own ? (
          <ShareChat thread={thread} snapshot={snapshot} go={go} />
        ) : (
          <button type="button" className="quiet" disabled={fork.busy} onClick={fork.start}>
            Continue in my tool
          </button>
        )}
        {own && tree && <OpenIn worktree={tree} />}
        <CopyLink to={{ kind: "thread", machine: thread.machine, thread: thread.id }} />
        <div className="toggles" role="group" aria-label="Side panel">
          {panels.map((id) => {
            const { name, icon: Icon } = PANELS[id];
            return (
              <button
                key={id}
                type="button"
                className="icon-button"
                aria-label={name}
                title={name}
                aria-pressed={panel === id}
                onClick={() => show(panel === id ? null : id)}
              >
                <Icon aria-hidden="true" />
              </button>
            );
          })}
        </div>
      </header>
      {!own && machine && !machine.online && (
        <p className="banner" role="status">
          {machine.name} is offline.{" "}
          {machine.last_seen && `Last seen ${distance(machine.last_seen, now)}. `}
          The chat continues when it is back.
        </p>
      )}
      <ForkPanel fork={fork} />
      <WarningBanner thread={thread} snapshot={snapshot} go={go} />
      <div className="workspace">
        {chat ? (
          <ChatView
            thread={thread}
            chat={chat}
            own={own}
            loadEarlier={loadEarlier}
            snapshot={snapshot}
          />
        ) : (
          <NoChat
            person={own ? null : personOf(machine)}
            problem={problem}
            onDiff={() => show("diff")}
          />
        )}
        {panel && (
          <aside className="side" style={{ width }} aria-label={PANELS[panel].name}>
            <div
              className="grip"
              onPointerDown={(event) => event.currentTarget.setPointerCapture(event.pointerId)}
              onPointerMove={resize}
            />
            <div className="side-header">
              <h2>{PANELS[panel].name}</h2>
              <button
                type="button"
                className="icon-button"
                aria-label="Close panel"
                onClick={() => show(null)}
              >
                <X aria-hidden="true" />
              </button>
            </div>
            {panel === "live" ? (
              <LiveTab
                thread={thread}
                snapshot={snapshot}
                colors={colors}
                start={page.kind === "change" ? page.seq : null}
                now={now}
              />
            ) : panel === "diff" ? (
              <DiffTab
                thread={thread}
                snapshot={snapshot}
                colors={colors}
                file={page.kind === "file" ? page.path : null}
              />
            ) : panel === "environment" ? (
              <EnvironmentTab thread={thread} snapshot={snapshot} />
            ) : (
              <TerminalTab thread={thread} snapshot={snapshot} />
            )}
          </aside>
        )}
      </div>
    </>
  );
}

function Viewers({ names }: { names: string[] }) {
  return (
    <ul className="viewers" aria-label="Also in this chat">
      {names.map((name) => (
        <li key={name} title={`${name} is here`}>
          <span aria-hidden="true">{name.slice(0, 1).toUpperCase()}</span>
          <span className="hidden">{name}</span>
        </li>
      ))}
    </ul>
  );
}

function NoChat({
  person,
  problem,
  onDiff,
}: {
  person: string | null;
  problem: string | null;
  onDiff: () => void;
}) {
  if (!problem) return <p className="chat detail center">Loading the chat…</p>;
  return (
    <div className="chat empty center" role="status">
      <h1>{person ? `You haven't joined ${person}'s chat` : "The chat can't be shown"}</h1>
      <p>
        {person
          ? `${person} has to choose “Share live” in this thread first. You can already see the file changes they share.`
          : problem}
      </p>
      <button type="button" onClick={onDiff}>
        Show the diff
      </button>
    </div>
  );
}
