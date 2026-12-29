import type { ContextMenuSource, ScopedThreadRef } from "@t3tools/contracts";
import { type MouseEvent, useState } from "react";

import {
  PreviewCard,
  PreviewCardPopup,
  PreviewCardTrigger,
} from "../../components/ui/preview-card";
import { isContextMenuOpen } from "../../contextMenuFallback";
import { contextMenuSourceOf, openContextMenuFromKeyboard } from "../../contextMenuSource";
import { observeResize } from "../../lib/observeResize";
import { cn } from "../../lib/utils";
import { Avatar } from "./Avatar";
import type { Person } from "../people-state";
import { PersonCard, stateOf } from "./PersonCard";
import { shortName } from "./sharing";

export type ShowMenu = (at: { x: number; y: number }, source: ContextMenuSource) => void;

export const menuHandlers = (show: ShowMenu) => ({
  onContextMenu: (event: MouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    show({ x: event.clientX, y: event.clientY }, contextMenuSourceOf(event));
  },
  onKeyDown: openContextMenuFromKeyboard,
});

export function Tile({
  person,
  open,
  controls,
  unread,
  onClick,
  onMenu,
  onOpenThread,
  onMessage,
  onChooseAi,
}: {
  person: Person;
  /** Their devices show below. */
  open: boolean;
  controls: string;
  /** Messages from them. */
  unread: number;
  onClick: () => void;
  onMenu: ShowMenu;
  onOpenThread: (thread: ScopedThreadRef) => void;
  onMessage: () => void;
  onChooseAi: () => void;
}) {
  const [card, setCard] = useState(false);
  // Beside the sidebar, so that it covers neither the other tiles nor the devices below.
  const [offset, setOffset] = useState(0);
  const { name, you } = person;
  const { online, working, label } = stateOf(person);
  const leave =
    <A extends unknown[]>(action: (...args: A) => void) =>
    (...args: A) => {
      setCard(false);
      action(...args);
    };
  return (
    <PreviewCard open={card} onOpenChange={(next) => setCard(next && !isContextMenuOpen())}>
      <PreviewCardTrigger
        ref={(tile: HTMLElement | null) => {
          const sidebar = tile?.closest("section");
          if (!tile || !sidebar) return;
          return observeResize(sidebar, () =>
            setOffset(
              sidebar.getBoundingClientRect().right - tile.getBoundingClientRect().right + 6,
            ),
          );
        }}
        delay={500}
        closeDelay={150}
        render={<button type="button" />}
        aria-expanded={open}
        aria-controls={open ? controls : undefined}
        aria-label={`${you ? "You" : name}, ${label.toLowerCase()}${unread > 0 ? `, ${unread} unread` : ""}`}
        onClick={leave(onClick)}
        {...menuHandlers(leave(onMenu))}
        className="group relative flex min-w-0 cursor-pointer flex-col items-center gap-1 rounded-lg py-1 outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
      >
        <span className="relative size-10">
          <Avatar
            person={person.key}
            name={name}
            asleep={!online}
            className={cn(
              "size-full rounded-[28%] outline-2 outline-transparent outline-offset-1 transition-[outline-color] duration-150 group-hover:outline-sidebar-foreground/15 motion-reduce:transition-none",
              open && "outline-sidebar-foreground/45 group-hover:outline-sidebar-foreground/45",
            )}
          />
          {online ? (
            <span
              className={cn(
                "absolute -right-0.5 -bottom-0.5 size-2.5 rounded-full ring-2 ring-sidebar",
                working > 0 ? "bg-info" : "bg-success",
              )}
            >
              {working > 0 ? (
                <span className="absolute inset-0 animate-ping rounded-full bg-info opacity-60 motion-reduce:hidden" />
              ) : null}
            </span>
          ) : null}
          {unread > 0 ? (
            <span className="absolute -top-1 -right-1 min-w-4 rounded-full bg-warning px-1 text-center font-semibold text-2xs text-black leading-4 ring-2 ring-sidebar">
              {unread > 99 ? "99+" : unread}
            </span>
          ) : null}
        </span>
        <span
          className={cn(
            "w-full truncate text-center text-2xs text-sidebar-muted-foreground group-hover:text-sidebar-foreground",
            open && "font-medium text-sidebar-foreground",
          )}
        >
          {you ? "You" : shortName(name)}
        </span>
        {open ? (
          <span
            aria-hidden
            className="absolute -bottom-1 left-1/2 h-1.5 w-3 -translate-x-1/2 bg-sidebar-control-surface [clip-path:polygon(50%_0,100%_100%,0_100%)]"
          />
        ) : null}
      </PreviewCardTrigger>
      <PreviewCardPopup side="right" align="start" sideOffset={offset}>
        <PersonCard
          person={person}
          onOpenThread={leave(onOpenThread)}
          onMessage={leave(onMessage)}
          onChooseAi={leave(onChooseAi)}
        />
      </PreviewCardPopup>
    </PreviewCard>
  );
}
