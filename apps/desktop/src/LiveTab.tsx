import { useEffect, useMemo, useState } from "react";
import * as v from "valibot";
import { type AuthorColors, AuthorLabel } from "./authors";
import { daemon, describe, type Snapshot } from "./daemon";
import { opaqueReason, timeOf } from "./format";
import { ChangeEvent, Revision, type Thread } from "./protocol";
import { RevisionView } from "./RevisionView";

const HISTORY = 1000;
const PLAY_MS = 700;

/** Follows the newest change, or stays at one of them. */
type Position = { kind: "live" } | { kind: "at"; seq: number };

type Shown = { step: ChangeEvent; revision: Revision };

/** Every change in the thread's worktrees since it started, oldest first. */
function useTimeline(thread: Thread, link: Snapshot["link"]) {
  const [steps, setSteps] = useState<ReadonlyMap<number, ChangeEvent> | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const { id } = thread;
  const worktrees = thread.worktrees.join();

  useEffect(() => {
    if (link.kind !== "live") return;
    const watched = new Set<string>(worktrees.split(","));
    let current = true;
    const stop = daemon.onEvent((event) => {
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
          params: { around: id, newest: true, limit: HISTORY, brief: true },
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
  }, [link, id, worktrees]);

  return { steps, problem };
}

export function LiveTab({
  thread,
  snapshot,
  colors,
}: {
  thread: Thread;
  snapshot: Snapshot;
  colors: AuthorColors;
}) {
  const { link, threads } = snapshot;
  const { steps: all, problem } = useTimeline(thread, link);
  const [position, setPosition] = useState<Position>({ kind: "live" });
  const [playing, setPlaying] = useState(false);
  const [onlyThis, setOnlyThis] = useState(false);
  const [shown, setShown] = useState<Shown | null>(null);
  const [fileProblem, setFileProblem] = useState<string | null>(null);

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
    let current = true;
    link.connection.call({ method: "file", params: { change: step.seq } }, Revision).then(
      (revision) => {
        if (!current) return;
        setShown({ step, revision });
        setFileProblem(null);
      },
      (error: unknown) => {
        if (current) setFileProblem(describe(error));
      },
    );
    return () => {
      current = false;
    };
  }, [link, step]);

  useEffect(() => {
    if (!playing) return;
    const timer = setTimeout(() => {
      if (next) {
        setPosition({ kind: "at", seq: next.seq });
      } else {
        setPlaying(false);
        setPosition({ kind: "live" });
      }
    }, PLAY_MS);
    return () => clearTimeout(timer);
  }, [playing, next]);

  const go = (to: number) => {
    const target = steps[to];
    setPlaying(false);
    if (target) setPosition({ kind: "at", seq: target.seq });
  };

  const play = () => {
    // From the end there is nothing left to play, so start over.
    const start = index === last ? steps[0] : step;
    if (start) setPosition({ kind: "at", seq: start.seq });
    setPlaying(true);
  };

  if (problem) return <p className="notice">{problem}</p>;
  if (!all) return <p className="notice">Loading changes…</p>;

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
  return (
    <div className="tab">
      <div className="toolbar">
        <span className="path" title={step.path}>
          {step.path}
        </span>
        <span className={`kind ${step.kind}`}>{step.kind}</span>
        <AuthorLabel author={step.author} colors={colors} threads={threads} />
        <span className="spacer" />
        {filter}
      </div>
      {fileProblem ? (
        <p className="notice">{fileProblem}</p>
      ) : reason ? (
        <p className="notice">{reason}</p>
      ) : shown ? (
        <RevisionView
          revision={shown.revision}
          path={shown.step.path}
          colors={colors}
          threads={threads}
        />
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
