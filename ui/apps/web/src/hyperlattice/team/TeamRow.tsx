import { useNavigate } from "@tanstack/react-router";
import { TriangleAlertIcon } from "lucide-react";
import { Fragment } from "react";

import { RelativeTimeLabel } from "../../components/sidebar/SidebarThreadRow";
import { cn } from "../../lib/utils";
import { buildThreadRouteParams } from "../../threadRoutes";
import { Avatar } from "../people/Avatar";
import { sayList, shortName } from "../people/sharing";
import type { Overlap, TeamThread } from "./team";

export function TeamRow({ row, overlap }: { row: TeamThread; overlap: Overlap | undefined }) {
  const navigate = useNavigate();
  const { owner, state } = row;
  const waitsForOther = state === "waiting" && !owner.you;
  const about = [row.agent, row.project, row.branch].filter(Boolean);
  return (
    <li className="@container">
      <button
        type="button"
        title={[
          row.title,
          `${owner.name} · ${row.device}`,
          ...(overlap ? [`Also changed by ${overlap.people.join(", ")}:`, ...overlap.files] : []),
        ].join("\n")}
        onClick={() =>
          void navigate({
            to: "/$environmentId/$threadId",
            params: buildThreadRouteParams({
              environmentId: row.environment,
              threadId: row.thread,
            }),
          })
        }
        className="flex w-full cursor-pointer items-center gap-3 rounded-lg px-2 py-2 text-start outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
      >
        <Avatar person={owner.key} name={owner.name} className="size-8 shrink-0 rounded-[28%]" />
        {/* Its parts go below each other where there is little room. */}
        <span className="flex min-w-0 flex-1 flex-col gap-x-3 @lg:flex-row @lg:items-center">
          <span className="min-w-0 @lg:flex-1">
            <span className="flex min-w-0 flex-col items-start gap-x-2 text-sm @lg:flex-row @lg:items-center">
              <bdi className="min-w-0 max-w-full truncate font-medium">{row.title}</bdi>
              {overlap ? <Warning overlap={overlap} /> : null}
            </span>
            <span className="block truncate text-muted-foreground text-xs">
              {owner.you ? "You" : <bdi>{owner.name}</bdi>}
              {about.map((text, index) => (
                // The three always come in this order.
                <Fragment key={index}>
                  {" · "}
                  <bdi>{text}</bdi>
                </Fragment>
              ))}
            </span>
          </span>
          <span
            className={cn(
              "flex max-w-full shrink-0 gap-1 text-xs @lg:max-w-[40%]",
              state === "waiting" && owner.you
                ? "text-warning-foreground"
                : state === "working"
                  ? "text-info-foreground"
                  : row.status === "Failed"
                    ? "text-destructive-foreground"
                    : "text-muted-foreground",
            )}
          >
            <span className="truncate">
              {row.status}
              {waitsForOther ? (
                <>
                  {" "}
                  <bdi>{shortName(owner.name)}</bdi>
                </>
              ) : null}
            </span>
            <span className="shrink-0 tabular-nums">
              {"· "}
              <RelativeTimeLabel timestamp={new Date(row.updatedAt).toISOString()} />
            </span>
          </span>
        </span>
      </button>
    </li>
  );
}

/** Here it also says who, as "both" could be any two of the people on the page. */
function Warning({ overlap: { files, people } }: { overlap: Overlap }) {
  const [first = ""] = files;
  const more = files.length - 1;
  return (
    <span className="flex max-w-full shrink-0 items-center gap-1 rounded-md bg-warning-surface px-1.5 text-warning-foreground text-xs @lg:max-w-1/2">
      <TriangleAlertIcon aria-hidden className="size-3.5 shrink-0" />
      <span className="truncate">
        <bdi>{sayList(people.map(shortName))}</bdi> also changed{" "}
        <bdi>{first.slice(first.lastIndexOf("/") + 1)}</bdi>
        {more > 0 ? ` +${more}` : null}
      </span>
    </span>
  );
}
