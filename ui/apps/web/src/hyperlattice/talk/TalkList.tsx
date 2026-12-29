import { useLocation, useRouter } from "@tanstack/react-router";
import { SquarePenIcon } from "lucide-react";
import { useId, useState } from "react";

import { RelativeTimeLabel } from "../../components/sidebar/SidebarThreadRow";
import { SidebarHeaderIconButton } from "../../components/sidebar/SidebarThreadHeader";
import { useSidebarMobile } from "../../components/ui/sidebar";
import { cn } from "../../lib/utils";
import { Avatar } from "../people/Avatar";
import type { Person } from "../people-state";
import { preview, talkPath } from "./order";
import { useTalks } from "./talks";

const SHOWN = 5;

/** Your conversations, latest first. */
export function TalkList({ people }: { people: readonly Person[] }) {
  const talks = useTalks();
  const { history } = useRouter();
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const current = useLocation({
    select: ({ pathname, search }) =>
      pathname === "/messages" ? ((search as { with?: string }).with ?? "") : null,
  });
  const [all, setAll] = useState(false);
  const heading = useId();
  if (!talks || (talks.length === 0 && people.every(({ you }) => you))) return null;
  const go = (path: string) => {
    if (isMobile) setOpenMobile(false);
    history.push(path);
  };
  const shown = all ? talks : talks.slice(0, SHOWN);
  return (
    <section aria-labelledby={heading} className="px-(--sidebar-content-inset) pb-1">
      <div className="flex h-7 items-center ps-2">
        <h2
          id={heading}
          className="flex-1 select-none font-medium text-sidebar-muted-foreground text-xs"
        >
          Messages
        </h2>
        <SidebarHeaderIconButton label="New message" onClick={() => go("/messages")}>
          <SquarePenIcon />
        </SidebarHeaderIconButton>
      </div>
      <ul className={cn("flex flex-col gap-px", all && "max-h-[35vh] overflow-y-auto")}>
        {shown.map(({ person, last, unread }) => {
          const known = people.find(({ key }) => key === person.id);
          const name = known?.name ?? person.name;
          return (
            <li key={person.id}>
              <button
                type="button"
                aria-current={current === person.id ? "page" : undefined}
                title={last ? preview(last.text) : undefined}
                onClick={() => go(talkPath(person.id))}
                className={cn(
                  "flex h-8 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-sm outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
                  current === person.id && "bg-sidebar-row-active",
                )}
              >
                <Avatar
                  person={person.id}
                  name={name}
                  asleep={!known?.devices.some(({ online }) => online)}
                  className="size-5 shrink-0 rounded-[28%]"
                />
                <span
                  className={cn(
                    "min-w-0 flex-1 truncate",
                    unread > 0
                      ? "font-medium text-sidebar-foreground"
                      : "text-sidebar-muted-foreground",
                  )}
                >
                  {name}
                </span>
                {unread > 0 ? (
                  <span className="font-medium text-warning-foreground text-xs tabular-nums">
                    {unread}
                    <span className="sr-only"> unread</span>
                  </span>
                ) : null}
                <span className="text-sidebar-muted-foreground text-xs tabular-nums">
                  <RelativeTimeLabel timestamp={last?.at ?? null} />
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {talks.length === 0 ? (
        <button
          type="button"
          onClick={() => go("/messages")}
          className="w-full cursor-pointer rounded-lg px-2 py-1 text-left text-sidebar-muted-foreground text-xs outline-none hover:bg-sidebar-row-hover hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          Write to someone
        </button>
      ) : talks.length > SHOWN ? (
        <button
          type="button"
          onClick={() => setAll(!all)}
          className="cursor-pointer rounded-md px-2 py-1 text-sidebar-muted-foreground text-xs outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          {all ? "Show less" : `Show ${talks.length - SHOWN} more`}
        </button>
      ) : null}
    </section>
  );
}
