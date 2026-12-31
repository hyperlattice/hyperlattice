import { InboxIcon } from "lucide-react";
import type { Ref } from "react";

import { cn } from "../../../lib/utils";

/** Sidebar entry. The badge counts questions and finished work still to review. */
export function InboxButton({
  buttonRef,
  count,
  controls,
  onClick,
  active = false,
}: {
  buttonRef: Ref<HTMLButtonElement>;
  count: number;
  controls: string;
  onClick: () => void;
  active?: boolean;
}) {
  return (
    <div className="px-(--sidebar-content-inset) pb-1">
      <button
        type="button"
        ref={buttonRef}
        aria-expanded={active}
        aria-controls={controls}
        onClick={onClick}
        className={cn(
          "flex h-8 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-sm outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
          active && "bg-sidebar-row-active",
        )}
      >
        <InboxIcon aria-hidden className="mx-0.5 size-4 shrink-0 text-(--sidebar-icon-color)" />
        <span className="min-w-0 flex-1 truncate text-sidebar-foreground">Inbox</span>
        {count > 0 ? (
          <span className="min-w-4 rounded-full bg-warning px-1 text-center font-semibold text-2xs text-black leading-4 tabular-nums">
            <span aria-hidden>{count > 99 ? "99+" : count}</span>
            <span className="sr-only">
              {count}{" "}
              {count === 1 ? "thread waits" : "threads wait"} for you
            </span>
          </span>
        ) : null}
      </button>
    </div>
  );
}
