import { useLocation, useRouter } from "@tanstack/react-router";
import { UsersIcon } from "lucide-react";

import { useSidebarMobile } from "../../components/ui/sidebar";
import { useNowMinute } from "../../hooks/useNowMinute";
import { cn } from "../../lib/utils";
import { useQuietThreadShells } from "../../state/entities";
import type { Person } from "../people-state";
import { countNeedingYou } from "./team";

/** Opens the Team page. It only counts what waits for you, so that the number is worth a look. */
export function TeamLink({ people }: { people: readonly Person[] }) {
  const threads = useQuietThreadShells();
  const now = Date.parse(`${useNowMinute()}:00.000Z`);
  const { history } = useRouter();
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const active = useLocation({ select: ({ pathname }) => pathname === "/team" });
  const count = countNeedingYou(people, threads, now);
  return (
    <div className="px-(--sidebar-content-inset) pb-1">
      <button
        type="button"
        aria-current={active ? "page" : undefined}
        onClick={() => {
          if (isMobile) setOpenMobile(false);
          history.push("/team");
        }}
        className={cn(
          "flex h-8 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-sm outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
          active && "bg-sidebar-row-active",
        )}
      >
        <UsersIcon aria-hidden className="mx-0.5 size-4 shrink-0 text-(--sidebar-icon-color)" />
        <span className="min-w-0 flex-1 truncate text-sidebar-foreground">Team</span>
        {count > 0 ? (
          <span className="min-w-4 rounded-full bg-warning px-1 text-center font-semibold text-2xs text-black leading-4 tabular-nums">
            {count > 99 ? "99+" : count}
            <span className="sr-only"> {count === 1 ? "needs" : "need"} you</span>
          </span>
        ) : null}
      </button>
    </div>
  );
}
