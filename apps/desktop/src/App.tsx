import { useEffect, useMemo, useState } from "react";
import { daemon, type Snapshot, useDaemon } from "./daemon";
import { InboxPage } from "./InboxPage";
import { LoopPage } from "./LoopPage";
import { type Go, onLink, type Page } from "./links";
import { NewLoopPage } from "./NewLoopPage";
import { isHere, personOf } from "./people";
import type { MachineId } from "./protocol";
import { SettingsPage } from "./SettingsPage";
import { Sidebar } from "./Sidebar";
import { ThreadView } from "./ThreadView";

const CLOCK_MS = 20_000;

/** `page` is `null` until there is something to show. `count` grows with each move. */
type Visit = { page: Page | null; count: number };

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
  const [visit, setVisit] = useState<Visit>({ page: null, count: 0 });
  const [badLink, setBadLink] = useState(false);
  const { page } = visit;
  const go: Go = (page) => {
    setBadLink(false);
    setVisit(({ count }) => ({ page, count: count + 1 }));
  };

  useEffect(() => void daemon.connect({ start: true }), []);
  useEffect(
    () =>
      onLink((target) => {
        setBadLink(target === null);
        if (target) setVisit(({ count }) => ({ page: target, count: count + 1 }));
      }),
    [],
  );

  const threads = useMemo(
    () =>
      [...snapshot.threads.values()].sort((a, b) => b.updated_at.localeCompare(a.updated_at)),
    [snapshot.threads],
  );
  // Without a choice, this is the most recent thread at startup. It then stays put, because
  // the view must not jump whenever another agent does something.
  const [first] = threads;
  useEffect(() => {
    if (!first) return;
    const page: Page = { kind: "thread", machine: first.machine, thread: first.id };
    setVisit((visit) => (visit.page ? visit : { page, count: visit.count }));
  }, [first]);

  return (
    <div className="app">
      <Sidebar snapshot={snapshot} threads={threads} page={page} now={now} go={go} />
      <main>
        <LinkBanner link={snapshot.link} />
        {badLink && (
          <p className="banner problem" role="alert">
            <span>Hyperlattice can't open this link. Ask for a new one.</span>
            <button type="button" onClick={() => setBadLink(false)}>
              Close
            </button>
          </p>
        )}
        {snapshot.status && <Content visit={visit} snapshot={snapshot} now={now} go={go} />}
      </main>
    </div>
  );
}

function Content({
  visit: { page, count },
  snapshot,
  now,
  go,
}: {
  visit: Visit;
  snapshot: Snapshot;
  now: number;
  go: Go;
}) {
  if (!page) {
    return (
      <div className="empty">
        <h1>No agent threads yet</h1>
        <p>
          Start one in T3 Code, Claude Code, Codex, Cursor, Devin or Pi. It appears here within a few
          seconds, along with every file it changes.
        </p>
      </div>
    );
  }
  switch (page.kind) {
    case "thread":
    case "change":
    case "file": {
      const thread = snapshot.threads.get(page.thread);
      if (thread?.machine !== page.machine) {
        return <Missing what="thread" reason={whyHidden(page.machine, snapshot)} />;
      }
      return (
        <ThreadView
          // Going to a change or a file starts the view there, even when it is already open.
          key={page.kind === "thread" ? page.thread : `${page.thread} ${count}`}
          thread={thread}
          page={page}
          snapshot={snapshot}
          now={now}
          go={go}
        />
      );
    }
    case "loop":
    case "warning": {
      const loop = snapshot.loops.get(page.loop);
      if (!loop) {
        const reason =
          snapshot.loopsProblem ??
          "This machine isn't in that loop. Ask one of its admins to add you.";
        return <Missing what="loop" reason={reason} />;
      }
      return (
        <LoopPage
          key={loop.id}
          loop={loop}
          warning={page.kind === "warning" ? page.warning : null}
          snapshot={snapshot}
          now={now}
          go={go}
        />
      );
    }
    case "new_loop":
      return <NewLoopPage snapshot={snapshot} go={go} />;
    case "inbox":
      return <InboxPage snapshot={snapshot} now={now} go={go} />;
    case "settings":
      return (
        snapshot.settings && (
          <SettingsPage
            snapshot={snapshot}
            settings={snapshot.settings}
            section={page.section}
            now={now}
          />
        )
      );
    default: {
      const _exhaustive: never = page;
      return _exhaustive;
    }
  }
}

function whyHidden(id: MachineId, snapshot: Snapshot) {
  if (isHere(snapshot, id)) {
    return "This machine no longer knows this thread. Its session log may have been deleted.";
  }
  const machine = snapshot.machines.get(id);
  if (!machine) {
    return "It is on a machine that isn't paired with this one. Ask its owner for an invitation, then join it in Settings.";
  }
  const person = personOf(machine);
  return machine.online
    ? `${person} doesn't share it with you. Ask them to share the repository in Settings.`
    : `${machine.name} is offline, and this machine has not seen the thread before. Try again when it is back.`;
}

function Missing({ what, reason }: { what: string; reason: string }) {
  return (
    <div className="empty" role="status">
      <h1>You can't see this {what}</h1>
      <p>{reason}</p>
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
