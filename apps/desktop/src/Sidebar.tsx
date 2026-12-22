import { ChevronRight, Inbox, Laptop, Plus, Radio, Settings, Workflow } from "lucide-react";
import { type KeyboardEvent, useState } from "react";
import type { Snapshot } from "./daemon";
import { ago, distance, stateName, TOOL_NAMES, worktreeName } from "./format";
import type { Go, Page } from "./links";
import { isHere, personOf } from "./people";
import type { LoopView, Machine, MachineId, Thread, ThreadId } from "./protocol";

const RECENT_MS = 24 * 60 * 60 * 1000;
/** Idle threads shown per machine before "Show more". */
const IDLE_SHOWN = 15;

function threadOf(page: Page | null): ThreadId | null {
  return page && "thread" in page ? page.thread : null;
}

function loopOf(page: Page | null) {
  return page && "loop" in page ? page.loop : null;
}

/** This machine first, then the others by name. */
function inOrder(machines: Iterable<Machine>, here: MachineId | undefined) {
  return [...machines].sort(
    (a, b) => Number(b.id === here) - Number(a.id === here) || a.name.localeCompare(b.name),
  );
}

function groupBy<Item, Key>(items: Item[], keyOf: (item: Item) => Key) {
  const groups = new Map<Key, Item[]>();
  for (const item of items) {
    const key = keyOf(item);
    const group = groups.get(key);
    if (group) group.push(item);
    else groups.set(key, [item]);
  }
  return groups;
}

/** Up and Down move through the list, because Tab alone is slow with many threads. */
function moveFocus(event: KeyboardEvent<HTMLElement>) {
  const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
  if (step === 0) return;
  const items = [...event.currentTarget.querySelectorAll<HTMLElement>("button, summary")].filter(
    (item) => item.checkVisibility(),
  );
  const next = items[items.findIndex((item) => item === document.activeElement) + step];
  if (next) {
    event.preventDefault();
    next.focus();
  }
}

export function Sidebar({
  snapshot,
  threads,
  page,
  now,
  go,
}: {
  snapshot: Snapshot;
  threads: Thread[];
  page: Page | null;
  now: number;
  go: Go;
}) {
  const { status, machines, inbox } = snapshot;
  const byMachine = groupBy(threads, (thread) => thread.machine);
  return (
    <nav className="sidebar" aria-label="Threads, loops and settings" onKeyDown={moveFocus}>
      <p className="brand">Hyperlattice</p>
      <div className="machines">
        {inOrder(machines.values(), status?.machine.id).map((machine) => (
          <MachineThreads
            key={machine.id}
            machine={machine}
            threads={byMachine.get(machine.id) ?? []}
            snapshot={snapshot}
            selected={threadOf(page)}
            now={now}
            go={go}
          />
        ))}
        <LoopList snapshot={snapshot} page={page} go={go} />
      </div>
      <div className="bottom">
        <button
          type="button"
          aria-current={page?.kind === "inbox"}
          onClick={() => go({ kind: "inbox" })}
        >
          <Inbox aria-hidden="true" />
          <span className="name">Inbox</span>
          {inbox.length > 0 && (
            <span className="badge">
              {inbox.length}
              <span className="hidden"> waiting for your approval</span>
            </span>
          )}
        </button>
        <button
          type="button"
          aria-current={page?.kind === "settings"}
          onClick={() => go({ kind: "settings", section: null })}
        >
          <Settings aria-hidden="true" />
          <span className="name">Settings</span>
        </button>
      </div>
    </nav>
  );
}

function MachineThreads({
  machine,
  threads,
  snapshot,
  selected,
  now,
  go,
}: {
  machine: Machine;
  threads: Thread[];
  snapshot: Snapshot;
  selected: ThreadId | null;
  now: number;
  go: Go;
}) {
  const [showAll, setShowAll] = useState(false);
  const own = isHere(snapshot, machine.id);
  const online = own ? snapshot.link.kind === "live" : machine.online;
  const short = threads.filter(
    (thread, index) =>
      thread.id === selected ||
      thread.state !== "idle" ||
      (index < IDLE_SHOWN && now - Date.parse(thread.updated_at) < RECENT_MS),
  );
  const hidden = threads.length - short.length;
  const about = [
    own ? "This machine" : machine.owner,
    !own && !machine.online && machine.last_seen
      ? `Last seen ${distance(machine.last_seen, now)}`
      : !online && "Offline",
  ].filter(Boolean);

  return (
    <details className={online ? "machine" : "machine offline"} open>
      <summary>
        <ChevronRight className="chevron" aria-hidden="true" />
        <Laptop aria-hidden="true" />
        <h2>{machine.name}</h2>
        {own && snapshot.status?.paused && <span className="badge">Paused</span>}
        <span className="detail">{about.join(" · ")}</span>
        <span className={online ? "dot online" : "dot"} title={online ? "Online" : "Offline"} />
      </summary>
      <ul>
        {(showAll ? threads : short).map((thread) => (
          <ThreadRow
            key={thread.id}
            thread={thread}
            // The last known state of a machine that is gone says nothing about now.
            current={online}
            person={own ? null : personOf(machine)}
            selected={thread.id === selected}
            snapshot={snapshot}
            now={now}
            go={go}
          />
        ))}
      </ul>
      {threads.length === 0 && (
        <p className="detail none">{own ? "No agent threads yet" : "Shares no threads with you"}</p>
      )}
      {(hidden > 0 || showAll) && (
        <button type="button" className="more" onClick={() => setShowAll(!showAll)}>
          {showAll ? "Show fewer" : `Show ${hidden} more`}
        </button>
      )}
    </details>
  );
}

function ThreadRow({
  thread,
  current,
  person,
  selected,
  snapshot,
  now,
  go,
}: {
  thread: Thread;
  current: boolean;
  person: string | null;
  selected: boolean;
  snapshot: Snapshot;
  now: number;
  go: Go;
}) {
  const [first] = thread.worktrees;
  const tree = first && snapshot.worktrees.get(first);
  const state = current ? thread.state : "idle";
  const [worst] = snapshot.collisions.get(thread.id) ?? [];
  const waiting = snapshot.waiting.filter((message) => message.thread === thread.id).length;
  const open = snapshot.settings?.open_chats.includes(thread.id) ?? false;
  return (
    <li>
      <button
        type="button"
        className="thread"
        aria-current={selected}
        title={thread.title}
        onClick={() => go({ kind: "thread", machine: thread.machine, thread: thread.id })}
      >
        <span className="title">{thread.title}</span>
        {waiting > 0 ? (
          <span className="badge guest">
            {waiting}
            <span className="hidden"> messages from others wait for you</span>
          </span>
        ) : worst ? (
          <span className={`mark ${worst.warning.severity}`} title="Collides with another thread">
            !<span className="hidden"> Collides with another thread</span>
          </span>
        ) : (
          <span className={`when ${state}`}>
            {state === "idle" ? ago(thread.updated_at, now) : stateName(state, person)}
          </span>
        )}
        <span className="detail">
          {open && <Radio aria-label="Open to others" />}
          {[TOOL_NAMES[thread.tool], tree && worktreeName(tree)].filter(Boolean).join(" · ")}
        </span>
      </button>
    </li>
  );
}

function LoopList({ snapshot, page, go }: { snapshot: Snapshot; page: Page | null; go: Go }) {
  const { loops, loopsProblem } = snapshot;
  const about = (loop: LoopView) => {
    if (!loop.joined) return "Waits for you to join";
    const count = loop.warnings.filter(({ severity }) => severity !== "low").length;
    if (count > 0) return count === 1 ? "1 warning" : `${count} warnings`;
    return loop.members.length === 1 ? "1 member" : `${loop.members.length} members`;
  };
  return (
    <section className="loops" aria-labelledby="loops-title">
      <div className="heading">
        <h2 id="loops-title">Loops</h2>
        <button
          type="button"
          className="icon-button"
          aria-label="New loop"
          title="New loop"
          aria-current={page?.kind === "new_loop"}
          onClick={() => go({ kind: "new_loop" })}
        >
          <Plus aria-hidden="true" />
        </button>
      </div>
      {loopsProblem && <p className="detail">{loopsProblem}</p>}
      <ul>
        {[...loops.values()]
          .sort((a, b) => a.name.localeCompare(b.name))
          .map((loop) => (
            <li key={loop.id}>
              <button
                type="button"
                className="thread"
                aria-current={loopOf(page) === loop.id}
                title={loop.name}
                onClick={() => go({ kind: "loop", loop: loop.id })}
              >
                <span className="title">
                  <Workflow aria-hidden="true" />
                  {loop.name}
                </span>
                <span className="when">{about(loop)}</span>
              </button>
            </li>
          ))}
      </ul>
    </section>
  );
}
