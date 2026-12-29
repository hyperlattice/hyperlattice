import { scopeProjectRef, scopeThreadRef } from "@t3tools/client-runtime/environment";
import {
  type EnvironmentId,
  filesInCommonWith,
  type ProjectId,
  type ThreadId,
} from "@t3tools/contracts";
import { useNavigate } from "@tanstack/react-router";
import { TriangleAlertIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { createPortal } from "react-dom";

import { Button } from "../../components/ui/button";
import { useOwnerWindow } from "../../lib/ownerWindow";
import { useProject, useThreadWorkspace } from "../../state/entities";
import { buildThreadRouteParams } from "../../threadRoutes";
import { Avatar } from "../people/Avatar";
import { whileShown } from "../whileShown";
import { REFRESH_MS, useOthers } from "./ActivityRelay";
import { finishedFiles, uncommittedFiles } from "./changes";
import { type Changes, type OthersThread, repositoryOf } from "./others";

const SHOWN = 2;
const nameOf = (path: string) => path.slice(path.lastIndexOf("/") + 1);

type Props = {
  environment: EnvironmentId;
  thread: ThreadId;
  project: ProjectId;
  /** Where it shows. It adds nothing there while nobody else is at work. */
  lane: HTMLElement | null;
};

/** Others who work in this thread's repository now, and whether they changed the same files. */
export function OthersActivity({ environment, thread, project: projectId, lane }: Props) {
  const others = useOthers();
  const project = useProject(scopeProjectRef(environment, projectId));
  const workspace = useThreadWorkspace(scopeThreadRef(environment, thread));
  const repository = repositoryOf(project);
  const active = others.threads.filter(
    (other) =>
      other.repository === repository &&
      other.state !== "done" &&
      !(other.environment === environment && other.thread === thread),
  );
  if (lane === null || active.length === 0) return null;
  const folder = workspace?.worktreePath ?? project?.workspaceRoot ?? null;
  return createPortal(
    <Comparisons
      key={JSON.stringify([environment, thread, folder])}
      environment={environment}
      thread={thread}
      folder={folder}
      active={active}
      changes={others.changes}
    />,
    lane,
  );
}

/** Drop the lookup when the lane closes or the checkout changes. */
function Comparisons({
  environment,
  thread,
  folder,
  active,
  changes,
}: Pick<Props, "environment" | "thread"> & {
  folder: string | null;
  active: readonly OthersThread[];
  changes: ReadonlyMap<string, Changes>;
}) {
  const [sameFiles, setSameFiles] = useState(() => filesInCommonWith([]));
  const doc = useOwnerWindow().document;
  useEffect(() => {
    let stopped = false;
    const read = async () => {
      const found = await Promise.all([
        finishedFiles(environment, thread),
        folder === null ? null : uncommittedFiles(environment, folder),
      ]);
      if (stopped) return;
      const lookup = filesInCommonWith(found.flatMap((list) => list ?? []));
      setSameFiles(() => lookup);
    };
    const stop = whileShown(read, REFRESH_MS, doc);
    return () => {
      stopped = true;
      stop();
    };
  }, [environment, thread, folder, doc]);
  return (
    <OthersList
      rows={active.map((other) => ({
        ...other,
        same: sameFiles(changes.get(other.key)?.files ?? []),
      }))}
    />
  );
}

type Row = OthersThread & { same: readonly string[] };

function OthersList({ rows }: { rows: readonly Row[] }) {
  const [all, setAll] = useState(false);
  const navigate = useNavigate();
  const sorted = rows.toSorted((a, b) => Number(b.same.length > 0) - Number(a.same.length > 0));
  const hidden = sorted.length - SHOWN;
  return (
    <section
      aria-label="Others at work in this repository"
      className="mx-1 mb-1.5 flex max-h-[24vh] items-start gap-1 overflow-y-auto rounded-xl border border-border/70 bg-popover p-1 text-xs text-popover-foreground shadow-sm"
    >
      <span className="shrink-0 px-2 py-1 leading-5 text-muted-foreground max-sm:hidden">
        Also here
      </span>
      <ul className="min-w-0 flex-1">
        {(all ? sorted : sorted.slice(0, SHOWN)).map((row) => (
          <li key={row.key}>
            <button
              type="button"
              title={[`${row.person} · ${row.device}`, row.branch, ...row.same]
                .filter(Boolean)
                .join("\n")}
              onClick={() =>
                void navigate({
                  to: "/$environmentId/$threadId",
                  params: buildThreadRouteParams({
                    environmentId: row.environment,
                    threadId: row.thread,
                  }),
                })
              }
              className="flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1 text-start leading-5 outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
            >
              <Avatar person={row.personKey} name={row.person} className="size-5 shrink-0 rounded-md" />
              <span className="min-w-0 flex-1 truncate">
                <bdi className="font-medium">{row.person}</bdi>
                <span className="text-muted-foreground"> · {row.agent} · </span>
                <bdi>{row.title}</bdi>
                {row.state === "waiting" && (
                  <span className="text-muted-foreground"> · waiting for an answer</span>
                )}
              </span>
              {row.same.length > 0 && <SameFiles files={row.same} />}
            </button>
          </li>
        ))}
      </ul>
      {hidden > 0 && (
        <Button
          size="micro"
          variant="ghost"
          className="my-1 shrink-0"
          aria-expanded={all}
          onClick={() => setAll(!all)}
        >
          {all ? "Show fewer" : `${hidden} more`}
        </Button>
      )}
    </section>
  );
}

export function SameFiles({ files }: { files: readonly string[] }) {
  const [first = ""] = files;
  const more = files.length - 1;
  return (
    <span className="flex max-w-[45%] shrink-0 items-center gap-1 rounded-md bg-warning-surface px-1.5 text-warning-foreground">
      <TriangleAlertIcon aria-hidden className="size-3.5 shrink-0" />
      <span className="truncate">
        <span className="max-sm:sr-only">Both changed </span>
        <bdi>{nameOf(first)}</bdi>
        {more > 0 && ` +${more}`}
      </span>
    </span>
  );
}
