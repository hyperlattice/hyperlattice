import { useEffect, useMemo, useRef, useState } from "react";
import * as v from "valibot";
import { CopyLink } from "./actions";
import { type AuthorColors, AuthorLabel } from "./authors";
import { daemon, describe, type Snapshot } from "./daemon";
import { distance, opaqueReason, timeOf } from "./format";
import { ChangeEvent, Revision, type Thread } from "./protocol";
import { RevisionView } from "./RevisionView";

const HISTORY = 1000;
const PLAY_MS = 700;
/** Dragging the scrubber passes many changes. Only one that it rests on is loaded. */
const REST_MS = 50;

/** Follows the newest change, or stays at one of them. */
type Position = { kind: "live" } | { kind: "at"; seq: number };

type Shown = { step: ChangeEvent; revision: Revision };

/** Every change in the thread's worktrees since it started, oldest first. */
function useTimeline(thread: Thread, { link, arrivals }: Snapshot) {
  const [steps, setSteps] = useState<ReadonlyMap<number, ChangeEvent> | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const { id, machine } = thread;
  const worktrees = thread.worktrees.join();
  const arrival = arrivals.get(machine);

  useEffect(() => {
    if (link.kind !== "live") return;
    const watched = new Set<string>(worktrees.split(","));
    let current = true;
    const stop = daemon.onEvent(machine, (event) => {
      if (event.type === "change" && watched.has(event.worktree)) {
        setSteps((steps) => new Map(steps).set(event.seq, event));
      } else if (event.type === "attribution") {
        setSteps((steps) => {
          const step = steps?.get(event.change);
          return step ? new Map(steps).set(step.seq, { ...step, author: event.author }) : steps;
        });
      }
    });
    link.connection
      .call(
        {
          method: "changes",
          params: { machine, around: id, newest: true, limit: HISTORY, brief: true },
        },
        v.array(ChangeEvent),
      )
      .then(
        (loaded) => {
          if (!current) return;
          setProblem(null);
          // Changes may have arrived as events while this was loading.
          setSteps((steps) => {
            const all = new Map(steps);
            for (const step of loaded) all.set(step.seq, step);
            return new Map([...all].sort(([a], [b]) => a - b));
          });
        },
        (error: unknown) => {
          if (current) setProblem(describe(error));
        },
      );
    return () => {
      current = false;
      stop();
    };
  }, [link, arrival, machine, id, worktrees]);

  return { steps, problem };
}

export function LiveTab({
  thread,
  snapshot,
  colors,
  start,
  now,
}: {
  thread: Thread;
  snapshot: Snapshot;
  colors: AuthorColors;
  /** The change to show first, instead of the newest one. */
  start: number | null;
  now: number;
}) {
  const { link, threads } = snapshot;
  const { machine } = thread;
  const { steps: all, problem } = useTimeline(thread, snapshot);
  const [position, setPosition] = useState<Position>(
    start === null ? { kind: "live" } : { kind: "at", seq: start },
  );
  const [playing, setPlaying] = useState(false);
  const [onlyThis, setOnlyThis] = useState(false);
  const [shown, setShown] = useState<Shown | null>(null);
  const [fileProblem, setFileProblem] = useState<string | null>(null);
  const requests = useRef({ sent: 0, shown: 0 });

  const steps = useMemo(() => {
    const steps = [...(all?.values() ?? [])];
    return onlyThis
      ? steps.filter(({ author }) => author.kind === "thread" && author.thread === thread.id)
      : steps;
  }, [all, onlyThis, thread.id]);

  const last = steps.length - 1;
  const found =
    position.kind === "live" ? last : steps.findIndex((step) => step.seq >= position.seq);
  const index = found < 0 ? last : found;
  const step = steps[index];
  const next = steps[index + 1];

  useEffect(() => {
    if (link.kind !== "live" || !step) return;
    const load = async () => {
      const request = ++requests.current.sent;
      // While an agent writes quickly, each answer is already out of date when it arrives. It
      // is still shown, unless a later one was faster.
      const isNews = () => request > requests.current.shown;
      try {
        const revision = await link.connection.call(
          { method: "file", params: { machine, change: step.seq } },
          Revision,
        );
        if (!isNews()) return;
        setShown({ step, revision });
        setFileProblem(null);
      } catch (error) {
        if (!isNews()) return;
        setFileProblem(describe(error));
      }
      requests.current.shown = request;
    };
    const timer = setTimeout(() => void load(), REST_MS);
    return () => clearTimeout(timer);
  }, [link, machine, step]);

  // Another machine can take longer to answer than the replay takes to move on.
  const settled = fileProblem !== null || shown?.step.seq === step?.seq;
  useEffect(() => {
    if (!playing || !settled) return;
    const timer = setTimeout(() => {
      if (next) {
        setPosition({ kind: "at", seq: next.seq });
      } else {
        setPlaying(false);
        setPosition({ kind: "live" });
      }
    }, PLAY_MS);
    return () => clearTimeout(timer);
  }, [playing, settled, next]);

  const go = (to: number) => {
    const target = steps[to];
    setPlaying(false);
    if (target) setPosition({ kind: "at", seq: target.seq });
  };

  const play = () => {
    // From the end there is nothing left to play, so start over.
    const from = index === last ? steps[0] : step;
    if (from) setPosition({ kind: "at", seq: from.seq });
    setPlaying(true);
  };

  if (!all) return <p className="notice">{problem ?? "Loading changes…"}</p>;

  const filter = (
    <label className="check">
      <input
        type="checkbox"
        checked={onlyThis}
        onChange={(event) => setOnlyThis(event.target.checked)}
      />
      Only this thread
    </label>
  );
  if (!step) {
    return (
      <div className="tab">
        <div className="toolbar">
          <span className="spacer" />
          {filter}
        </div>
        <p className="notice">
          No changes yet. Edits show up here as soon as {onlyThis ? "this thread" : "an agent"} saves
          a file.
        </p>
      </div>
    );
  }

  const reason = opaqueReason(step.body);
  const gone = position.kind === "at" && position.seq === start && !all.has(start);
  return (
    <div className="tab">
      {problem && (
        <p className="banner problem" role="alert">
          {problem}
        </p>
      )}
      {gone && (
        <p className="banner" role="status">
          The change this link points to isn't in this thread's recent history. This is the closest
          one.
        </p>
      )}
      <div className="toolbar">
        <span className="path" title={step.path}>
          {step.path}
        </span>
        <span className={`kind ${step.kind}`}>{step.kind}</span>
        <AuthorLabel author={step.author} colors={colors} threads={threads} />
        <span className="spacer" />
        {filter}
        <CopyLink to={{ kind: "change", machine, thread: thread.id, seq: step.seq }} />
      </div>
      {fileProblem ? (
        <p className="notice">{fileProblem}</p>
      ) : reason ? (
        <p className="notice">{reason}</p>
      ) : shown ? (
        <>
          <Authors revision={shown.revision} colors={colors} threads={threads} />
          <div className={settled ? "shown" : "shown stale"} aria-busy={!settled}>
            <RevisionView
              revision={shown.revision}
              path={shown.step.path}
              colors={colors}
              threads={threads}
            />
          </div>
        </>
      ) : (
        <p className="notice">Loading the file…</p>
      )}
      <div className="scrubber">
        <button type="button" disabled={index === 0} onClick={() => go(index - 1)}>
          Previous
        </button>
        <button type="button" onClick={playing ? () => setPlaying(false) : play}>
          {playing ? "Pause" : "Replay"}
        </button>
        <button type="button" disabled={index === last} onClick={() => go(index + 1)}>
          Next
        </button>
        <div className="track">
          <svg viewBox={`0 0 ${steps.length} 1`} preserveAspectRatio="none" aria-hidden="true">
            {steps.map((step, at) => (
              <rect
                key={step.seq}
                x={at}
                width={1}
                height={1}
                style={{ fill: colors.of(step.author) }}
              />
            ))}
          </svg>
          <input
            type="range"
            min={0}
            max={last}
            value={index}
            aria-label="Change"
            aria-valuetext={`${step.path}, ${timeOf(step.at)}`}
            onChange={(event) => go(event.target.valueAsNumber)}
          />
        </div>
        <span className="count">
          {index + 1} of {steps.length}, {timeOf(step.at)}
          <br />
          {distance(step.at, now)}
        </span>
        <button
          type="button"
          className="follow"
          aria-pressed={position.kind === "live"}
          title="Jump to each new edit as it happens"
          onClick={() => {
            setPlaying(false);
            setPosition(position.kind === "live" ? { kind: "at", seq: step.seq } : { kind: "live" });
          }}
        >
          Follow
        </button>
      </div>
    </div>
  );
}

/** Explains the colors next to the lines. */
function Authors({
  revision,
  colors,
  threads,
}: {
  revision: Revision;
  colors: AuthorColors;
  threads: Snapshot["threads"];
}) {
  if (revision.authors.length === 0) return null;
  return (
    <ul className="authors" aria-label="Who wrote the marked lines">
      {revision.authors.map((author) => (
        <li key={author.kind === "thread" ? `${author.thread} ${author.certainty}` : "unknown"}>
          <AuthorLabel author={author} colors={colors} threads={threads} />
        </li>
      ))}
    </ul>
  );
}
