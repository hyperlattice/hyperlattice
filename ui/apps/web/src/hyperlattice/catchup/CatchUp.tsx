import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { isTauri } from "@tauri-apps/api/core";
import { XIcon } from "lucide-react";
import { Fragment, type ReactNode, type RefObject, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";

import { RelativeTime } from "../../components/RelativeTime";
import { Button } from "../../components/ui/button";
import { Spinner } from "../../components/ui/spinner";
import {
  useQuietThreadProjection,
  useQuietThreadShell,
  useThreadHistory,
} from "../../state/entities";
import { useEnvironmentConnected } from "../../state/environments";
import { useAction, useLinks } from "../links";
import { useHost } from "../people-state";
import { showFirst } from "./jump";
import { type Changed, changedSince, loadAround } from "./read";
import { stateNow, summarize, type Summary } from "./summary";
import { SharedThread } from "./SharedThread";
import { AWAY_MS, useVisit } from "./useVisit";
import type { Visit } from "./visits";

const SHOWN = 3;
const nameOf = (path: string) => path.slice(path.lastIndexOf("/") + 1);

type Place = { environment: EnvironmentId; thread: ThreadId };
type Props = Place & {
  /** The chat's column, where its timeline is. */
  root: RefObject<HTMLElement | null>;
  /** The status area above the composer. */
  lane: HTMLElement | null;
};

/** What happened in a thread while you were away, or before you first came. */
export function CatchUp({ environment, thread, root, lane }: Props) {
  const visit = useVisit(environment, thread);
  const { links } = useLinks();
  const host = useHost(environment);
  const [dismissed, setDismissed] = useState(0);
  // In someone else's thread the server's mark is theirs.
  const before = visit.before ?? (links && host === null ? visit.mark : null);
  const away = before !== null && visit.arrived - (before.at ?? before.seen) >= AWAY_MS;
  const first = before === null && host !== null;
  // Until the links are known, nobody can say who wrote what.
  if (links === null && isTauri()) return null;
  const showMissed = dismissed !== visit.arrived && (away || first);
  if (lane === null || (!showMissed && host === null)) return null;
  return createPortal(
    <>
      {showMissed && (
        <Missed
          key={visit.arrived}
          environment={environment}
          thread={thread}
          root={root}
          before={before}
          until={visit.until}
          me={links?.person.name ?? null}
          host={host}
          dismiss={() => setDismissed(visit.arrived)}
        />
      )}
      {host !== null && <SharedThread environment={environment} thread={thread} host={host} />}
    </>,
    lane,
  );
}

type MissedProps = Place & {
  root: Props["root"];
  before: Visit | null;
  until: number;
  me: string | null;
  host: string | null;
  dismiss: () => void;
};

/** For a thread that is still loading. */
const NOTHING: Parameters<typeof summarize>[0] = { messages: [], runs: [], runtimeRequests: [] };

function Missed({ before, until, me, host, dismiss, ...rest }: MissedProps) {
  const ref = scopeThreadRef(rest.environment, rest.thread);
  // Apart, because each tool call changes the projection, but few change one of these.
  const { messages, runs, runtimeRequests } = useQuietThreadProjection(ref)?.projection ?? NOTHING;
  const after = before?.seen ?? -Infinity;
  const summary = useMemo(
    () => summarize({ messages, runs, runtimeRequests }, { after, until }, me, host),
    [messages, runs, runtimeRequests, after, until, me, host],
  );
  // Whoever wrote here knows the thread, even if this computer does not remember it.
  const missed = before ? summary.news : !summary.yours && summary.asked !== null;
  // Changes arrive in order. After one from this visit, none from before it can follow, so there is
  // no need to keep watching a thread in which you missed nothing.
  const settled = !missed && summary.newest > until;
  useEffect(() => {
    if (settled) dismiss();
  }, [settled, dismiss]);
  if (!missed) return null;
  return <Strip {...rest} before={before} after={after} summary={summary} dismiss={dismiss} />;
}

function Strip({
  environment,
  thread,
  root,
  before,
  after,
  summary,
  dismiss,
}: Place & Pick<MissedProps, "root" | "before" | "dismiss"> & { after: number; summary: Summary }) {
  const ref = scopeThreadRef(environment, thread);
  const shell = useQuietThreadShell(ref);
  const history = useThreadHistory(ref);
  const connected = useEnvironmentConnected(environment);
  const { writers, finished, failed, starter, asked, places, lastOwn, newest } = summary;
  const files = useChanged(environment, thread, after, connected && summary.ended);
  const { busy, problem, run } = useAction();
  const [newestAtFirst] = useState(newest);
  // You sent something, so you have caught up. More history can only bring older messages of yours.
  const caughtUp = lastOwn > newestAtFirst;
  useEffect(() => {
    if (caughtUp) dismiss();
  }, [caughtUp, dismiss]);
  const jumping = useRef<AbortController | null>(null);
  // The timeline must not move on its own after you dismissed this or left.
  useEffect(() => () => jumping.current?.abort(), []);
  if (caughtUp) return null;

  const jump = async () => {
    const stop = new AbortController();
    jumping.current = stop;
    const partial = history.hasMoreHistory || (history.gaps?.length ?? 0) > 0;
    const load =
      connected && partial ? (message: string) => loadAround(environment, thread, message) : null;
    const column = root.current;
    const shown = column !== null && (await showFirst(column, places, load, stop.signal));
    if (stop.signal.aborted) return;
    if (!shown) throw new Error("That part of the thread can't be shown right now.");
    dismiss();
  };

  // A long thread opens with only its last turns, and then its first message is not known.
  const introduced = before === null && !history.hasMoreHistory;
  const least = summary.counted ? "" : "At least ";
  const facts: [string, ReactNode][] = [];
  if (writers.length > 0) {
    facts.push([
      "writers",
      <span key="writers" title={writers.join("\n")}>
        <Listed names={writers} /> wrote
      </span>,
    ]);
  }
  if (finished > 0) facts.push(["finished", `${least}${turns(finished)} finished`]);
  if (failed > 0) facts.push(["failed", `${least}${turns(failed)} failed`]);
  if (files && files.count > 0) {
    const more = files.count - files.paths.length;
    facts.push([
      "files",
      <span key="files" title={[...files.paths, ...(more > 0 ? [`+${more}`] : [])].join("\n")}>
        Changed <Listed names={files.paths.map(nameOf)} count={files.count} />
      </span>,
    ]);
  } else if (files === null && connected) {
    facts.push(["files", "Couldn't read which files changed"]);
  }
  const now = connected ? shell && stateNow(shell) : "Its device is offline";

  return (
    <section
      aria-label={before ? "Since you were here" : "New to this thread"}
      className="mx-1 mb-1.5 max-h-[24vh] overflow-y-auto rounded-xl border border-border/70 bg-popover px-3 py-2 text-xs leading-5 text-popover-foreground shadow-sm"
    >
      <div className="flex items-start gap-2">
        <p className="min-w-0 flex-1 font-medium [overflow-wrap:anywhere]">
          {before === null ? (
            <>
              New to this thread
              {introduced && (
                <span className="font-normal text-muted-foreground">
                  {" · Started by "}
                  {starter === null ? "an agent" : <bdi>{starter}</bdi>}
                </span>
              )}
            </>
          ) : before.at === null ? (
            "Since you were last here"
          ) : (
            <>
              Since you were here, <RelativeTime timestamp={new Date(before.at).toISOString()} />
            </>
          )}
        </p>
        {before && places.length > 0 && (
          // Not `disabled`: the keyboard would lose its place if the jump fails.
          <Button
            size="micro"
            variant="secondary"
            aria-disabled={busy}
            onClick={() => {
              if (!busy) void run(jump);
            }}
          >
            {busy && <Spinner />}
            Jump to where you left off
          </Button>
        )}
        <Button size="icon-micro" variant="ghost" aria-label="Dismiss" onClick={dismiss}>
          <XIcon />
        </Button>
      </div>
      {introduced && (
        <p className="line-clamp-2 [overflow-wrap:anywhere]">
          <span className="text-muted-foreground">First asked: </span>
          <bdi>{asked}</bdi>
        </p>
      )}
      <p className="text-muted-foreground [overflow-wrap:anywhere]">
        {/* Read out once it is known. What the thread does now changes too often for that. */}
        <span role="status">
          {facts.map(([key, fact], index) => (
            <Fragment key={key}>
              {index > 0 && " · "}
              {fact}
            </Fragment>
          ))}
        </span>
        {facts.length > 0 && now && " · "}
        {now}
      </p>
      {problem && (
        <p role="alert" className="text-destructive-foreground">
          {problem}
        </p>
      )}
    </section>
  );
}

const turns = (count: number) => (count === 1 ? "1 turn" : `${count} turns`);

/** The first few, each cut if it is very long, and how many more there are. */
function Listed({ names, count = names.length }: { names: readonly string[]; count?: number }) {
  const more = count - SHOWN;
  return (
    <>
      {names.slice(0, SHOWN).map((name, index) => (
        // Files in different folders can have the same name, and the order never changes.
        <Fragment key={`${index} ${name}`}>
          {index > 0 && ", "}
          <bdi className="inline-block max-w-48 truncate align-bottom text-foreground">{name}</bdi>
        </Fragment>
      ))}
      {more > 0 && ` +${more}`}
    </>
  );
}

/**
 * Read once, when the strip shows. A turn's files are not part of what the thread view has. `null` if
 * that failed: it is tried again when the connection comes back.
 */
function useChanged(environment: EnvironmentId, thread: ThreadId, after: number, wanted: boolean) {
  const [files, setFiles] = useState<Changed | null>();
  const known = Boolean(files);
  useEffect(() => {
    if (!wanted || known) return;
    let stopped = false;
    void changedSince(environment, thread, after).then((found) => {
      if (!stopped) setFiles(found);
    });
    return () => {
      stopped = true;
    };
  }, [environment, thread, after, wanted, known]);
  return files;
}
