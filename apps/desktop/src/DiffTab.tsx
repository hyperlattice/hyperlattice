import { memo, useEffect, useRef, useState } from "react";
import { type AuthorColors, AuthorLabel } from "./authors";
import { coalesce } from "./coalesce";
import { daemon, describe, type Snapshot } from "./daemon";
import { countLines, opaqueReason, worktreeName } from "./format";
import { isHere } from "./people";
import { Diff, type FileDiff, type Hunk, type Thread, type WorktreeId } from "./protocol";

const REFRESH_MS = 400;
/** Longer files start closed, so that one generated file does not bury the rest. */
const OPEN_LINES = 400;
const SHOWN_LINES = 2000;

type Start = "thread" | "head";

/** Keeps the last diff on screen when it can't be refreshed, such as when a machine goes away. */
function useDiff({
  thread: { id: thread, machine },
  worktree,
  start,
  snapshot: { link, arrivals },
}: {
  thread: Thread;
  worktree: WorktreeId | undefined;
  start: Start;
  snapshot: Snapshot;
}) {
  const of = `${worktree} ${start}`;
  const [loaded, setLoaded] = useState<{ of: string; files: FileDiff[] } | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const arrival = arrivals.get(machine);

  useEffect(() => {
    if (link.kind !== "live" || !worktree) return;
    let current = true;
    const base = start === "head" ? "head" : { thread };
    const load = async () => {
      try {
        const { files } = await link.connection.call(
          { method: "diff", params: { machine, worktree, base } },
          Diff,
        );
        if (!current) return;
        setLoaded({ of, files });
        setProblem(null);
      } catch (error) {
        if (current) setProblem(describe(error));
      }
    };
    const { now, request, cancel } = coalesce(load, REFRESH_MS);
    const stop = daemon.onEvent(machine, (event) => {
      const relevant =
        event.type === "attribution" ||
        (event.type === "change" && event.worktree === worktree) ||
        (event.type === "worktree" && event.id === worktree);
      if (relevant) request();
    });
    setProblem(null);
    void now();
    return () => {
      current = false;
      cancel();
      stop();
    };
  }, [link, arrival, thread, machine, worktree, start, of]);

  return { files: loaded?.of === of ? loaded.files : null, problem };
}

export function DiffTab({
  thread,
  snapshot,
  colors,
  file: wanted,
}: {
  thread: Thread;
  snapshot: Snapshot;
  colors: AuthorColors;
  /** The file to scroll to first. */
  file: string | null;
}) {
  const { threads, worktrees } = snapshot;
  const [start, setStart] = useState<Start>("thread");
  const [chosen, setChosen] = useState<WorktreeId | null>(null);
  const [onlyThis, setOnlyThis] = useState(false);
  const [toggled, setToggled] = useState<ReadonlySet<string>>(new Set());
  const trees = thread.worktrees.flatMap((id) => worktrees.get(id) ?? []);
  const worktree = trees.find((tree) => tree.id === chosen) ?? trees[0];
  const { files, problem } = useDiff({ thread, worktree: worktree?.id, start, snapshot });

  if (!worktree) {
    return (
      <p className="notice">
        {isHere(snapshot, thread.machine)
          ? "This thread isn't working in a Git repository, so there is nothing to compare with."
          : "This thread's repository isn't shared with you."}
      </p>
    );
  }
  const visible = files?.filter(
    ({ authors }) =>
      !onlyThis ||
      authors.some((author) => author.kind === "thread" && author.thread === thread.id),
  );
  const toggle = (path: string) => {
    const next = new Set(toggled);
    if (!next.delete(path)) next.add(path);
    setToggled(next);
  };

  return (
    <div className="tab">
      <div className="toolbar">
        <fieldset className="choice">
          <legend className="hidden">Compare with</legend>
          {(["thread", "head"] as const).map((value) => (
            <label key={value}>
              <input
                type="radio"
                name="base"
                checked={start === value}
                onChange={() => setStart(value)}
              />
              {value === "thread" ? "Since the thread started" : "Since the last commit"}
            </label>
          ))}
        </fieldset>
        {trees.length > 1 && (
          <select
            aria-label="Worktree"
            value={worktree.id}
            onChange={(event) =>
              setChosen(trees.find((tree) => tree.id === event.target.value)?.id ?? null)
            }
          >
            {trees.map((tree) => (
              <option key={tree.id} value={tree.id}>
                {worktreeName(tree)}
              </option>
            ))}
          </select>
        )}
        <span className="spacer" />
        <label className="check">
          <input
            type="checkbox"
            checked={onlyThis}
            onChange={(event) => setOnlyThis(event.target.checked)}
          />
          Only files this thread changed
        </label>
      </div>
      {problem && files && (
        <p className="banner problem" role="alert">
          {problem}
        </p>
      )}
      {wanted !== null && files && !files.some(({ path }) => path === wanted) && (
        <p className="banner" role="status">
          <span>
            This comparison has no changes in <code>{wanted}</code>.
          </span>
        </p>
      )}
      {!visible ? (
        <p className="notice">{problem ?? "Loading changes…"}</p>
      ) : visible.length === 0 ? (
        <p className="notice">
          {start === "head"
            ? "Nothing has changed since the last commit."
            : "Nothing has changed since this thread started."}
        </p>
      ) : (
        <div className="files">
          {visible.map((file) => (
            <FileSection
              key={file.path}
              file={file}
              wanted={file.path === wanted}
              toggled={toggled.has(file.path)}
              onToggle={toggle}
              authors={file.authors.map((author) => (
                <AuthorLabel
                  key={author.kind === "thread" ? author.thread : "unknown"}
                  author={author}
                  colors={colors}
                  threads={threads}
                />
              ))}
            />
          ))}
        </div>
      )}
    </div>
  );
}

function FileSection({
  file,
  wanted,
  toggled,
  onToggle,
  authors,
}: {
  file: FileDiff;
  /** The reader came for this file, so it starts open and in view. */
  wanted: boolean;
  toggled: boolean;
  onToggle: (path: string) => void;
  authors: React.ReactNode;
}) {
  const { added, removed } = countLines(file.body);
  const open = (wanted || added + removed <= OPEN_LINES) !== toggled;
  const section = useRef<HTMLElement>(null);
  useEffect(() => {
    if (wanted) section.current?.scrollIntoView({ block: "start" });
  }, [wanted]);
  return (
    <section ref={section} className="file">
      <h3>
        <button type="button" aria-expanded={open} onClick={() => onToggle(file.path)}>
          <span className="path">{file.path}</span>
          <span className={`kind ${file.kind}`}>{file.kind}</span>
          <span className="added">+{added}</span>
          <span className="removed">−{removed}</span>
          <span className="spacer" />
          {authors}
        </button>
      </h3>
      {open &&
        ("hunks" in file.body ? (
          <Hunks hunks={file.body.hunks} />
        ) : (
          <p className="notice">{opaqueReason(file.body)}</p>
        ))}
    </section>
  );
}

type Row = { key: string; kind: "gap" | "added" | "removed" | "same"; old: string; now: string; text: string };

function rows(hunks: Hunk[]) {
  const rows: Row[] = [];
  for (const hunk of hunks) {
    let old = hunk.old_start;
    let now = hunk.new_start;
    if (rows.length > 0) {
      rows.push({ key: `gap-${old}-${now}`, kind: "gap", old: "", now: "", text: "⋯" });
    }
    for (const line of hunk.lines) {
      const text = line.slice(1);
      const key = `${old}-${now}-${line[0]}`;
      if (line.startsWith("+")) {
        rows.push({ key, kind: "added", old: "", now: String(now++), text });
      } else if (line.startsWith("-")) {
        rows.push({ key, kind: "removed", old: String(old++), now: "", text });
      } else {
        rows.push({ key, kind: "same", old: String(old++), now: String(now++), text });
      }
    }
  }
  return rows;
}

export const Hunks = memo(function Hunks({ hunks }: { hunks: Hunk[] }) {
  const [all, setAll] = useState(false);
  const lines = rows(hunks);
  const shown = all ? lines : lines.slice(0, SHOWN_LINES);
  return (
    <>
      <div className="hunks">
        {shown.map((row) => (
          <div key={row.key} className={`line ${row.kind}`}>
            <span className="number">{row.old}</span>
            <span className="number">{row.now}</span>
            <span className="text">{row.text}</span>
          </div>
        ))}
      </div>
      {shown.length < lines.length && (
        <button type="button" className="more" onClick={() => setAll(true)}>
          Show {lines.length - shown.length} more lines
        </button>
      )}
    </>
  );
});
